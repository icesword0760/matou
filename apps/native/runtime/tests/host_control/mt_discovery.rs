use super::*;
use crate::mt_cli::{Client, run_with};

fn cli(
    harness: &mut Harness,
    token: &str,
    args: &[&str],
    expected: (i32, &str, &str),
    label: &str,
) -> Result<()> {
    let endpoint = harness.server.endpoint.path.clone().into_os_string();
    let before = snapshot(&harness.observe, harness.root.path())?;
    let actual = harness.drive(|| {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_with(
            &args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>(),
            || (Some(endpoint), Some(token.to_owned())),
            &mut stdout,
            &mut stderr,
        );
        Ok((code, stdout, stderr))
    })?;
    assert_eq!(
        (actual.0, actual.1.as_slice(), actual.2.as_slice()),
        (expected.0, expected.1.as_bytes(), expected.2.as_bytes()),
        "{label}"
    );
    assert_eq!(snapshot(&harness.observe, harness.root.path())?, before);
    println!("PASS {label}");
    Ok(())
}

fn pretty_line(value: &Value) -> String {
    format!("{}\n", serde_json::to_string_pretty(value).unwrap())
}

#[test]
fn real_control_discovery_matches_frozen_text_and_ordered_json() -> Result<()> {
    let mut base = Harness::new(false, false, GENERATION, fixed_now, IDLE_TIMEOUT)?;
    let token = base.token(RUN, MANAGED_SCOPES, NOW)?;
    let identity = frozen_case("cli-identify-text");
    let text = identity["expected_response"]["stdout"][0].as_str().unwrap();
    cli(
        &mut base,
        &token,
        &["identify"],
        (0, &format!("{text}\n"), ""),
        "cli-identify-text",
    )?;
    let fixture = frozen_case("identify-caller");
    let identity = &fixture["expected_response"]["frames"][0]["result"];
    cli(
        &mut base,
        &token,
        &["identify", "--json"],
        (0, &pretty_line(identity), ""),
        "cli-identify-json",
    )?;

    let mut graph = Harness::new(true, false, GENERATION, fixed_now, IDLE_TIMEOUT)?;
    let token = graph.token(RUN, MANAGED_SCOPES, NOW)?;
    let fixture = frozen_case("list-scopes");
    let expected = &fixture["expected_response"]["frames"];
    let identity_on_graph = json!({
        "caller": identity["caller"],
        "target": expected[0]["result"]["targets"][0],
    });
    cli(
        &mut graph,
        &token,
        &["identify", "--json"],
        (0, &pretty_line(&identity_on_graph), ""),
        "cli-identify-json-on-two-layer-graph",
    )?;
    cli(
        &mut graph,
        &token,
        &["identify"],
        (0, &format!("{text}\n"), ""),
        "cli-identify-text-on-two-layer-graph",
    )?;
    for (label, flags, frame, text) in [
        (
            "cli-list-current",
            Vec::new(),
            0,
            "1. Shell [shell] /__fixture__/workspace\n2. Peer [shell] /__fixture__/workspace\n",
        ),
        (
            "cli-list-all",
            vec!["--all"],
            2,
            "1. Shell [shell] /__fixture__/workspace\n2. Peer [shell] /__fixture__/workspace\n1. Child [shell] /__fixture__/workspace\n1. Shell [shell] /__fixture__/workspace\n",
        ),
    ] {
        let mut args = vec!["list"];
        args.extend(flags);
        cli(
            &mut graph,
            &token,
            &args,
            (0, text, ""),
            &format!("{label}-text"),
        )?;
        args.push("--json");
        cli(
            &mut graph,
            &token,
            &args,
            (0, &pretty_line(&expected[frame]["result"]), ""),
            &format!("{label}-json-order-revision"),
        )?;
    }
    Ok(())
}

#[test]
fn real_control_lists_other_workspaces_and_denies_revoked_token() -> Result<()> {
    let mut graph = Harness::new(true, true, GENERATION, fixed_now, IDLE_TIMEOUT)?;
    let token = graph.token(RUN, MANAGED_SCOPES, NOW)?;
    let endpoint = graph.server.endpoint.path.clone();
    let all = graph.drive(|| {
        let result = Client::new(&endpoint, &token)
            .unwrap()
            .request("host.list", json!({"scope": "all"}))
            .unwrap();
        Ok(result.unwrap())
    })?;
    let targets = all["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 5);
    assert_eq!(
        targets
            .iter()
            .filter(|target| target["workspace"]["name"] == "Secondary")
            .count(),
        1
    );
    cli(
        &mut graph,
        &token,
        &["list", "--all", "--json"],
        (0, &pretty_line(&all), ""),
        "cli-list-all-cross-workspace",
    )?;
    graph.server.runs().revoke(RUN);
    let fixture = frozen_case("wire-run-token-revoked");
    let error = &fixture["expected_response"]["frames"][1]["error"];
    cli(
        &mut graph,
        &token,
        &["list", "--all", "--json"],
        (4, "", &pretty_line(error)),
        "cli-token-revoked",
    )?;
    Ok(())
}

#[test]
fn real_control_round_trips_encoded_selectors_and_public_errors() -> Result<()> {
    let mut graph = Harness::new(true, false, GENERATION, fixed_now, IDLE_TIMEOUT)?;
    let main = graph.token(RUN, &[READ, "host.list"], NOW)?;
    let issue = |run: &str, id| {
        graph
            .server
            .state
            .tokens
            .issue(run, &fixture_id(id), &[READ, "host.list"], NOW)
    };
    let peer = issue("peer-run", 16)?;
    let child = issue("child-run", 25)?;
    let before = snapshot(&graph.observe, graph.root.path())?;
    let endpoint = graph.server.endpoint.path.clone();
    let mut resolve = |token: &str, target: &str| {
        graph.drive(|| {
            let client = Client::new(&endpoint, token).unwrap();
            let selector = client.terminal_selector(target).unwrap();
            Ok(client.request(READ, screen_params(selector)))
        })
    };
    for (token, input, expected) in [
        (&main, "self", "previous terminal output"),
        (&main, "right", "peer terminal output"),
        (&peer, "left", "previous terminal output"),
        (&child, "parent", "previous terminal output"),
        (&main, "child", "fixture child output"),
        (&main, "child:1", "fixture child output"),
        (&main, "sibling:2", "peer terminal output"),
        (&main, &fixture_id(25), "fixture child output"),
    ] {
        let result = resolve(token, input)?.unwrap().unwrap();
        assert_eq!(result["text"], expected);
        println!("PASS cli-selector-{input}");
    }
    let missing = frozen_case("selector-missing-id-name-position");
    let errors = &missing["expected_response"]["frames"];
    for (target, frame, name) in [
        (fixture_id(999), 0, "missing-id"),
        ("sibling:3".into(), 2, "sibling-out-of-range"),
    ] {
        let error = resolve(&main, &target)?.unwrap_err();
        assert_eq!(error.exit_code(), 3);
        assert_eq!(
            format!("{}\n", error.format(true)),
            pretty_line(&errors[frame]["error"])
        );
        assert_eq!(
            error.format(false),
            errors[frame]["error"]["message"].as_str().unwrap()
        );
        println!("PASS cli-selector-{name}");
    }
    let stale_fixture = frozen_case("stale-terminal-sibling");
    let stale = graph.drive(|| {
        let client = Client::new(&endpoint, &main).unwrap();
        let mut selector = client
            .terminal_selector(&format!("session:{}", fixture_id(25)))
            .unwrap();
        selector["projectionRevision"] = json!("older-revision");
        Ok(client.request(READ, screen_params(selector)).unwrap_err())
    })?;
    assert_eq!(stale.exit_code(), 3);
    assert_eq!(
        format!("{}\n", stale.format(true)),
        pretty_line(&stale_fixture["expected_response"]["frames"][0]["error"])
    );
    println!("PASS cli-selector-stale-ref");

    graph.server.projection_aliases = Some(|targets| {
        for target in targets {
            if [fixture_id(8), fixture_id(25)].contains(&target.session_id) {
                target.reference = "legacy:shared".into();
            }
        }
    });
    let ambiguous = graph.drive(|| {
        let client = Client::new(&endpoint, &main).unwrap();
        let selector = client.terminal_selector("legacy:shared").unwrap();
        Ok(client.request(READ, screen_params(selector)).unwrap_err())
    })?;
    let fixture = frozen_case("selector-legacy-ref-ambiguity");
    let expected = &fixture["expected_response"]["frames"][0]["error"];
    assert_eq!(ambiguous.exit_code(), 3);
    assert_eq!(
        format!("{}\n", ambiguous.format(true)),
        pretty_line(expected)
    );
    let paths = expected["details"]["candidates"].as_array().unwrap();
    assert_eq!(
        ambiguous.format(false),
        format!(
            "{}\n候选项：\n1. {}\n2. {}",
            expected["message"].as_str().unwrap(),
            paths[0]["humanPath"].as_str().unwrap(),
            paths[1]["humanPath"].as_str().unwrap()
        )
    );
    assert_eq!(snapshot(&graph.observe, graph.root.path())?, before);
    println!("PASS cli-selector-ambiguous-ref");
    Ok(())
}

#[test]
fn mt_list_and_unfocused_navigation_follow_fixed_card_order() -> Result<()> {
    use matou_native_core::session_graph::{
        ReorderSessionCardsInput, reorder_session_cards, set_dynamic_card_sort,
    };

    let mut harness = Harness::new(true, false, GENERATION, fixed_now, IDLE_TIMEOUT)?;
    let first = fixture_id(8);
    let peer = fixture_id(16);
    let hierarchy = hierarchy_ids(2);
    let db = harness.owner.control_storage();
    db.execute(
        "INSERT INTO app_windows (id, kind, state, created_at, updated_at)
         VALUES ('detached-card', 'detached-terminal', 'visible', ?1, ?1)",
        [NOW + 5],
    )?;
    db.execute(
        "INSERT INTO scene_windows (id, scene_id, native_window_key, state, created_at, updated_at)
         VALUES ('detached-card', ?1, 'detached-card', 'detached', ?2, ?2)",
        params![hierarchy.scene_id, NOW + 5],
    )?;
    db.execute(
        "UPDATE session_mounts SET scene_window_id = 'detached-card' WHERE session_id = ?",
        [&peer],
    )?;
    set_dynamic_card_sort(db, &command("fix-card-order"), false, NOW, NOW)?;
    let graph = reorder_session_cards(
        db,
        &command("reorder-cards"),
        &ReorderSessionCardsInput {
            scene_id: hierarchy.scene_id.clone(),
            parent_session_id: None,
            ordered_session_ids: vec![peer.clone(), first.clone()],
            now: NOW,
        },
        Some(WINDOW),
        NOW,
    )?;
    let graph_roots: Vec<_> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node.get("parentSessionId").is_none())
        .map(|node| node["sessionId"].as_str().unwrap())
        .collect();
    assert_eq!(graph_roots, [&peer, &first]);
    assert_eq!(graph["nodes"][0]["detachedWindowId"], "detached-card");

    let token = harness.token(RUN, MANAGED_SCOPES, NOW)?;
    for args in [&["list", "--json"][..], &["list", "--all", "--json"][..]] {
        let endpoint = harness.server.endpoint.path.clone().into_os_string();
        let listing: Value = harness.drive(|| {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let code = run_with(
                &args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>(),
                || (Some(endpoint), Some(token.clone())),
                &mut stdout,
                &mut stderr,
            );
            assert_eq!(code, 0, "{}", String::from_utf8_lossy(&stderr));
            Ok(serde_json::from_slice(&stdout)?)
        })?;
        let targets: Vec<_> = listing["targets"]
            .as_array()
            .context("mt list targets")?
            .iter()
            .filter(|target| target["sessionId"] == peer || target["sessionId"] == first)
            .collect();
        assert_eq!(targets[0]["sessionId"], peer, "{args:?}");
        assert_eq!(targets[0]["session"]["ordinal"], 1);
        assert_eq!(targets[0]["window"]["id"], "detached-card");
        assert_eq!(targets[1]["sessionId"], first, "{args:?}");
        assert_eq!(targets[1]["session"]["ordinal"], 2);
    }

    let db = harness.owner.control_storage();
    db.execute("UPDATE window_scene_focus SET active_session_id = NULL", [])?;
    let anchor = switch_anchor(
        db,
        WINDOW,
        &hierarchy.workspace_id,
        Some(&hierarchy.task_id),
        Some(&hierarchy.scene_id),
    )
    .map_err(|error| anyhow::anyhow!("default focus: {}", error.message))?;
    assert_eq!(anchor, peer);
    Ok(())
}

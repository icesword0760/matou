use super::*;
use serde_json::Value;

fn card_ids(graph: &Value) -> Vec<&str> {
    graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["sessionId"].as_str().unwrap())
        .collect()
}

fn graph_after(child: &mut RuntimeChild, accept: impl Fn(&Value) -> bool) -> Result<Value> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.event(deadline, true)? {
            Event::Graph(graph) if accept(&graph) => return Ok(graph),
            Event::Diagnostic(error) => bail!("card layout: {error}"),
            Event::Closed => bail!("host closed while waiting for card layout"),
            _ => {}
        }
    }
}

fn shutdown(child: &mut RuntimeChild) -> Result<()> {
    child.send(Command::Shutdown)?;
    let diagnostics = child.closed()?;
    let (status, stderr) = child.wait()?;
    ensure!(
        status.success() && diagnostics.is_empty(),
        "{diagnostics:?}: {stderr}"
    );
    Ok(())
}

#[test]
fn card_sort_reorder_and_width_survive_runtime_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut child = RuntimeChild::spawn(root.path())?;
    child.hello()?;
    let scene_id = child.scene.clone();
    let session_id = child.session.clone();
    child.send(Command::CreateShellSibling {
        scene_id: scene_id.clone(),
        source_session_id: session_id.clone(),
        parent_session_id: None,
    })?;
    let deadline = Instant::now() + TIMEOUT;
    let before = loop {
        match child.event(deadline, true)? {
            Event::Navigation { graph, .. } if card_ids(&graph).len() == 2 => break graph,
            Event::NavigationFailed { message, .. } | Event::Diagnostic(message) => {
                bail!("{message}")
            }
            _ => {}
        }
    };
    assert_eq!(before["dynamicCardSort"], true);
    let mut reordered: Vec<String> = card_ids(&before).into_iter().map(str::to_owned).collect();
    reordered.reverse();

    child.send(Command::SetCardDynamicSort {
        request_id: 1,
        enabled: false,
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::CardDynamicSortResult {
            request_id,
            enabled,
            error,
        } = child.event(deadline, true)?
        {
            assert_eq!((request_id, enabled, error), (1, false, None));
            break;
        }
    }
    let frozen = graph_after(&mut child, |graph| graph["dynamicCardSort"] == false)?;
    assert_eq!(card_ids(&frozen), card_ids(&before));
    child.send(Command::ReorderSessionCards {
        scene_id: scene_id.clone(),
        parent_session_id: None,
        ordered_session_ids: reordered.clone(),
    })?;
    graph_after(&mut child, |graph| card_ids(graph) == reordered)?;
    child.send(Command::SetSessionCardWidth {
        scene_id: scene_id.clone(),
        session_id: session_id.clone(),
        custom_width: Some(780.0),
    })?;
    graph_after(&mut child, |graph| {
        graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["sessionId"] == session_id && node["customWidth"] == 780.0)
    })?;
    shutdown(&mut child)?;

    let mut child = RuntimeChild::spawn(root.path())?;
    let restored = child.connect_graph()?;
    assert_eq!(restored["dynamicCardSort"], false);
    assert_eq!(card_ids(&restored), reordered);
    let position = reordered.iter().position(|id| id == &session_id).unwrap();
    assert_eq!(restored["nodes"][position]["customWidth"], 780.0);
    child.send(Command::SetSessionCardWidth {
        scene_id,
        session_id,
        custom_width: None,
    })?;
    graph_after(&mut child, |graph| {
        graph["nodes"][position].get("customWidth").is_none()
    })?;
    shutdown(&mut child)?;

    let mut child = RuntimeChild::spawn(root.path())?;
    let restored = child.connect_graph()?;
    assert_eq!(card_ids(&restored), reordered);
    assert!(restored["nodes"][position].get("customWidth").is_none());
    shutdown(&mut child)
}

#[test]
fn third_card_sort_mode_acknowledges_and_survives_runtime_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut child = RuntimeChild::spawn(root.path())?;
    child.hello()?;
    use matou_native_core::session_graph::CardSortMode;
    child.send(Command::SetCardSortMode {
        request_id: 27,
        mode: CardSortMode::KeepInteractionPosition,
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::CardSortModeResult {
            request_id,
            mode,
            error,
        } = child.event(deadline, true)?
        {
            assert_eq!(
                (request_id, mode, error),
                (27, CardSortMode::KeepInteractionPosition, None)
            );
            break;
        }
    }
    let graph = graph_after(&mut child, |graph| {
        graph["cardSortMode"] == "keep-interaction-position"
    })?;
    assert_eq!(graph["dynamicCardSort"], true);
    shutdown(&mut child)?;

    let mut child = RuntimeChild::spawn(root.path())?;
    let restored = child.connect_graph()?;
    assert_eq!(restored["cardSortMode"], "keep-interaction-position");
    assert_eq!(restored["dynamicCardSort"], true);
    shutdown(&mut child)
}

#[test]
fn protected_card_focus_echoes_each_request_and_identifies_a_failed_focus() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut child = RuntimeChild::spawn(root.path())?;
    child.hello()?;
    let scene_id = child.scene.clone();
    let a = child.session.clone();
    child.send(Command::CreateShellSibling {
        scene_id: scene_id.clone(),
        source_session_id: a.clone(),
        parent_session_id: None,
    })?;
    let deadline = Instant::now() + TIMEOUT;
    let b = loop {
        if let Event::Navigation { graph, .. } = child.event(deadline, true)?
            && card_ids(&graph).len() == 2
        {
            break card_ids(&graph)
                .into_iter()
                .find(|id| *id != a)
                .unwrap()
                .to_owned();
        }
    };
    for (request_id, session_id) in [
        (31, a.clone()),
        (32, b.clone()),
        (33, a.clone()),
        (34, "missing-card".into()),
    ] {
        child.send(Command::FocusSessionCard {
            scene_id: scene_id.clone(),
            session_id,
            request_id,
        })?;
    }
    let deadline = Instant::now() + TIMEOUT;
    let mut replies = Vec::new();
    let mut missing = false;
    while replies.len() < 3 || !missing {
        match child.event(deadline, true)? {
            Event::Navigation { graph, .. } => {
                if let Some(request_id) = graph["cardFocusRequestId"].as_u64() {
                    replies.push((
                        request_id,
                        graph["focusedSessionId"].as_str().unwrap().to_owned(),
                    ));
                }
            }
            Event::CardFocusFailed {
                request_id,
                message,
            } => {
                assert_eq!(request_id, 34);
                assert!(!message.is_empty());
                missing = true;
            }
            Event::Diagnostic(message) => bail!("{message}"),
            _ => {}
        }
    }
    assert_eq!(replies, [(31, a.clone()), (32, b), (33, a)]);
    shutdown(&mut child)
}

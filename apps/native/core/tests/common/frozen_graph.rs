use serde_json::{Value, json};

/// Compare the fields recorded in the frozen graph and receipt exports.
/// The current Fork fields are tested against live Core projections separately.
pub fn apply_graph_defaults(value: &mut Value) {
    let graph = if value.get("graph").is_some() {
        &mut value["graph"]
    } else {
        value
    };
    if graph.get("nodes").is_some_and(Value::is_array) {
        let graph = graph.as_object_mut().expect("session graph");
        let enabled = graph.entry("dynamicCardSort").or_insert(json!(true)) != false;
        graph
            .entry("cardSortMode")
            .or_insert_with(|| json!(if enabled { "recent-activity" } else { "manual" }));
    }
    if let Some(nodes) = graph.get_mut("nodes").and_then(Value::as_array_mut) {
        for node in nodes {
            let node = node.as_object_mut().expect("session graph node");
            node.entry("permissionMode").or_insert_with(|| json!("default"));
            for field in ["forkDisabledReason", "forkBindingId", "forkSourceMounted"] {
                node.remove(field);
            }
        }
    }
}

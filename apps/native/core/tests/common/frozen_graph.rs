use serde_json::{Value, json};

/// The frozen fixtures predate card sorting and permission projection in graphs and receipts.
pub fn apply_graph_defaults(value: &mut Value) {
    let graph = if value.get("graph").is_some() {
        &mut value["graph"]
    } else {
        value
    };
    if graph.get("nodes").is_some_and(Value::is_array) {
        graph.as_object_mut()
            .expect("session graph")
            .entry("dynamicCardSort")
            .or_insert(json!(true));
    }
    if let Some(nodes) = graph.get_mut("nodes").and_then(Value::as_array_mut) {
        for node in nodes {
            node.as_object_mut()
                .expect("session graph node")
                .entry("permissionMode")
                .or_insert_with(|| json!("default"));
        }
    }
}

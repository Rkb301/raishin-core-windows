//! Read-only acceptance probe. Separate developer example, never bundled in the app.
fn main() {
    let mut system = raishin_core::system::SystemCollector::default();
    let report = serde_json::json!({"system":system.collect(),"gpu":raishin_core::system::gpu(),"storage":raishin_core::system::volumes(),"ollama":raishin_core::provider::collect(true)});
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}

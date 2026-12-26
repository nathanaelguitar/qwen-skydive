//! `cargo run -p skydive-core --example probe [endpoint] [model]`: one text-only round trip.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let ep = a.get(1).map(String::as_str).unwrap_or(skydive_core::Config::DEFAULT_ENDPOINT);
    let model = a.get(2).map(String::as_str).unwrap_or(skydive_core::Config::DEFAULT_MODEL);
    std::process::exit(skydive_core::selftest::probe_server(ep, model, None));
}

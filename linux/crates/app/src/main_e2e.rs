//! `qwen-skydive-e2e`: TEST-ONLY build of the same program (cargo feature `test-xtest-input`:
//! the kill switch and input monitor accept XTEST input from other programs). Never ship it.
fn main() {
    eprintln!("skydive: !!! TEST BUILD (test-xtest-input): XTEST input from other programs counts as a person. Not for real use. !!!");
    skydive_input::actionlog_banner();
    let code = skydive_app::real_main();
    std::process::exit(code);
}

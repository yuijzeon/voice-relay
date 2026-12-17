#[test]
fn relay_cli_passes_full_loopback() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_voice-relay-rust"))
        .arg("loopback")
        .output()
        .expect("start loopback CLI");
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let summary = String::from_utf8_lossy(&output.stdout);
    for check in ["rtp-client-to-cpa-parity", "rtp-cpa-to-client-parity", "text-cpa-to-client-delegation-decode", "http-live-session-happy-path", "udp-send-failures-zero"] {
        assert!(summary.contains(&format!("[PASS] {check}:")), "missing {check}:\n{summary}");
    }
}

#[cfg(unix)]
#[test]
fn shell_client_scenarios_pass() {
    let status = std::process::Command::new("sh")
        .arg("client/test/run.sh")
        .status()
        .expect("run client test script");
    assert!(status.success());
}

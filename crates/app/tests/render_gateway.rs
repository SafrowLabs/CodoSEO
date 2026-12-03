//! The `render-gateway` role: it starts only when asked for by name, refuses to start without
//! its secret and the browser's address, and is not listed in the help.

use assert_cmd::cargo::cargo_bin_cmd;

const VARS: [&str; 5] = [
    "CODOSEO_RENDER_TOKEN",
    "CODOSEO_RENDER_CHROME",
    "CODOSEO_RENDER_PROXY_BIND",
    "CODOSEO_RENDER_RELAY_BIND",
    "CODOSEO_MODE",
];

#[test]
fn the_gateway_will_not_start_without_its_settings() {
    let mut cmd = cargo_bin_cmd!("codoseo");
    for v in VARS {
        cmd.env_remove(v);
    }
    let out = cmd.arg("render-gateway").output().expect("the binary runs");
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("CODOSEO_RENDER_TOKEN"), "{err}");

    let mut cmd = cargo_bin_cmd!("codoseo");
    for v in VARS {
        cmd.env_remove(v);
    }
    let out = cmd
        .arg("render-gateway")
        .env("CODOSEO_RENDER_TOKEN", "too-short")
        .env("CODOSEO_RENDER_CHROME", "chrome:9222")
        .output()
        .expect("the binary runs");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("at least 32"));
}

#[test]
fn the_gateway_is_not_in_the_help() {
    let out = cargo_bin_cmd!("codoseo")
        .arg("--help")
        .output()
        .expect("the binary runs");
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("worker"), "{help}");
    assert!(!help.contains("render-gateway"), "{help}");
}

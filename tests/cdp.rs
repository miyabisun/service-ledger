use serde_json::json;
use std::path::Path;

#[path = "support/cdp.rs"]
mod cdp;

#[test]
fn chrome_args_include_required_headless_flags_and_exclude_single_process() {
    let args = cdp::chrome_args(Path::new("/tmp/test-profile"));

    for required in [
        "--remote-debugging-port=0",
        "--user-data-dir=/tmp/test-profile",
        "--window-size=1280,800",
        "--hide-scrollbars",
        "--no-first-run",
        "--no-default-browser-check",
        "--no-proxy-server",
        "--password-store=basic",
        "--use-mock-keychain",
        "--disable-gpu",
        "--disable-dev-shm-usage",
    ] {
        assert!(
            args.iter().any(|arg| arg == required),
            "missing required chrome flag {required}: {args:?}"
        );
    }
    assert!(
        !args.iter().any(|arg| arg.starts_with("--single-process")),
        "must not pass --single-process: {args:?}"
    );
}

#[test]
fn parse_ws_url_extracts_devtools_endpoint_from_stderr_log() {
    let log =
        "\nDevTools listening on ws://127.0.0.1:40359/devtools/browser/97ace592\n[WARNING] noise\n";
    assert_eq!(
        cdp::parse_ws_url(log).as_deref(),
        Some("ws://127.0.0.1:40359/devtools/browser/97ace592"),
        "should extract the DevTools WebSocket URL from stderr log"
    );
    assert_eq!(
        cdp::parse_ws_url("[WARNING] no endpoint yet\n"),
        None,
        "should return None until DevTools prints its listening URL"
    );
}

#[test]
fn normalize_cdp_url_handles_empty_valid_and_invalid_values() {
    assert_eq!(
        cdp::normalize_cdp_url(None),
        Ok(None),
        "unset CHROME_CDP_URL should launch a managed browser"
    );
    assert_eq!(
        cdp::normalize_cdp_url(Some("   ")),
        Ok(None),
        "blank CHROME_CDP_URL should launch a managed browser"
    );
    assert_eq!(
        cdp::normalize_cdp_url(Some(" ws://127.0.0.1:9222/devtools/browser/abc \n")),
        Ok(Some("ws://127.0.0.1:9222/devtools/browser/abc".to_owned())),
        "ws:// URL should be trimmed and accepted"
    );
    assert_eq!(
        cdp::normalize_cdp_url(Some("wss://example.test/devtools/browser/abc")),
        Ok(Some("wss://example.test/devtools/browser/abc".to_owned())),
        "wss:// URL should be accepted"
    );
    assert!(
        cdp::normalize_cdp_url(Some("http://127.0.0.1:9222")).is_err(),
        "non-WebSocket URL should be rejected"
    );
}

#[test]
fn truthy_follows_javascript_semantics() {
    for falsy in [json!(null), json!(false), json!(0), json!(0.0), json!("")] {
        assert!(!cdp::truthy(&falsy), "{falsy} should be falsy");
    }
    for truthy in [
        json!(true),
        json!(1),
        json!(-1),
        json!("ok"),
        json!([]),
        json!({}),
    ] {
        assert!(cdp::truthy(&truthy), "{truthy} should be truthy");
    }
}

#[test]
fn wrap_js_normalizes_args_and_guards_trailing_line_comments() {
    let no_args = cdp::wrap_js("return 1; // comment", &json!(null));
    assert!(
        no_args.contains("return 1; // comment\n}).apply(null, [])"),
        "null args should become [] and trailing comment must not swallow closing brace: {no_args}"
    );

    let single = cdp::wrap_js("return arguments[0];", &json!("card"));
    assert!(
        single.ends_with(".apply(null, [\"card\"])"),
        "scalar arg should be wrapped in a 1-element array: {single}"
    );

    let many = cdp::wrap_js("return arguments.length;", &json!([1, "two"]));
    assert!(
        many.ends_with(".apply(null, [1,\"two\"])"),
        "array args should be forwarded as-is: {many}"
    );
}

#[test]
fn key_spec_maps_supported_keys_and_modifiers() {
    assert_eq!(
        cdp::key_spec("Escape"),
        Some(cdp::KeySpec {
            key: "Escape",
            code: "Escape",
            virtual_key: 27,
            modifiers: 0,
            down_type: "rawKeyDown",
            text: "",
        }),
        "Escape should use rawKeyDown with virtual key 27"
    );
    assert_eq!(
        cdp::key_spec("Tab"),
        Some(cdp::KeySpec {
            key: "Tab",
            code: "Tab",
            virtual_key: 9,
            modifiers: 0,
            down_type: "rawKeyDown",
            text: "",
        }),
        "Tab should use rawKeyDown with virtual key 9"
    );
    assert_eq!(
        cdp::key_spec("Shift+Tab"),
        Some(cdp::KeySpec {
            key: "Tab",
            code: "Tab",
            virtual_key: 9,
            modifiers: 8,
            down_type: "rawKeyDown",
            text: "",
        }),
        "Shift+Tab should set Shift modifier bit (8)"
    );
    assert_eq!(
        cdp::key_spec("Enter"),
        Some(cdp::KeySpec {
            key: "Enter",
            code: "Enter",
            virtual_key: 13,
            modifiers: 0,
            down_type: "keyDown",
            text: "\r",
        }),
        "Enter should use keyDown with carriage return text"
    );
    assert_eq!(
        cdp::key_spec("ArrowLeft").map(|k| k.virtual_key),
        Some(37),
        "ArrowLeft should map to virtual key 37"
    );
    assert_eq!(
        cdp::key_spec("ArrowRight").map(|k| k.virtual_key),
        Some(39),
        "ArrowRight should map to virtual key 39"
    );
    assert_eq!(
        cdp::key_spec("UnknownKey"),
        None,
        "unknown key should return None"
    );
}

#[test]
fn mouse_spec_maps_supported_actions() {
    assert_eq!(
        cdp::mouse_spec("pressed"),
        Some(cdp::MouseSpec {
            event_type: "mousePressed",
            button: "left",
            buttons: 1,
            clicks: 1,
        }),
        "pressed should dispatch left mousePressed with buttons=1"
    );
    assert_eq!(
        cdp::mouse_spec("moved"),
        Some(cdp::MouseSpec {
            event_type: "mouseMoved",
            button: "none",
            buttons: 0,
            clicks: 0,
        }),
        "moved should dispatch mouseMoved with no held button"
    );
    assert_eq!(
        cdp::mouse_spec("released"),
        Some(cdp::MouseSpec {
            event_type: "mouseReleased",
            button: "left",
            buttons: 0,
            clicks: 1,
        }),
        "released should dispatch left mouseReleased with buttons=0"
    );
    assert_eq!(
        cdp::mouse_spec("dragged"),
        None,
        "unsupported mouse kind should return None"
    );
}

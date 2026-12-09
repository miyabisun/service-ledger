//! Pure helpers for driving `chrome-headless-shell` over the Chrome `DevTools` Protocol.
use serde_json::{Value, json};
use std::path::Path;

const DEVTOOLS_PREFIX: &str = "DevTools listening on ";

/// Key dispatch metadata for `Input.dispatchKeyEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec {
    pub key: &'static str,
    pub code: &'static str,
    pub virtual_key: u32,
    pub modifiers: u32,
    pub down_type: &'static str,
    pub text: &'static str,
}

/// Mouse dispatch metadata for `Input.dispatchMouseEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseSpec {
    pub event_type: &'static str,
    pub button: &'static str,
    pub buttons: u32,
    pub clicks: u32,
}

/// Command-line flags for launching `chrome-headless-shell` on headless Linux.
///
/// Includes the proxy/keychain/GPU/shm flags required to prevent D-Bus and proxy hangs,
/// and omits `--single-process`.
pub fn chrome_args(profile_dir: &Path) -> Vec<String> {
    vec![
        "--remote-debugging-port=0".to_owned(),
        format!("--user-data-dir={}", profile_dir.display()),
        // without the scroll bars hidden a narrow window loses 15px to one
        "--window-size=1280,800".to_owned(),
        "--hide-scrollbars".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--no-proxy-server".to_owned(),
        "--password-store=basic".to_owned(),
        "--use-mock-keychain".to_owned(),
        "--disable-gpu".to_owned(),
        "--disable-dev-shm-usage".to_owned(),
    ]
}

/// Extracts the `DevTools` WebSocket URL printed to stderr by `chrome-headless-shell`.
pub fn parse_ws_url(log: &str) -> Option<String> {
    log.lines().find_map(|line| {
        let rest = line.split_once(DEVTOOLS_PREFIX)?.1.trim();
        (rest.starts_with("ws://") || rest.starts_with("wss://")).then(|| rest.to_owned())
    })
}

/// Validates an optional `CHROME_CDP_URL` environment variable value.
pub fn normalize_cdp_url(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if value.starts_with("ws://") || value.starts_with("wss://") {
        Ok(Some(value.to_owned()))
    } else {
        Err(format!(
            "CHROME_CDP_URL must start with ws:// or wss:// (got {value:?})"
        ))
    }
}

/// Whether a JSON value is one JavaScript takes for true.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(yes) => *yes,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Wraps a script body and `arguments` array into an async IIFE for `Runtime.evaluate`.
pub fn wrap_js(script: &str, args: &Value) -> String {
    let normalized = match args {
        Value::Array(_) => args.clone(),
        Value::Null => json!([]),
        one => json!([one]),
    };
    let serialized = serde_json::to_string(&normalized).unwrap_or_else(|_| "[]".to_owned());
    format!("(async function() {{\n{script}\n}}).apply(null, {serialized})")
}

/// Maps a supported key name to its dispatch specification for `Input.dispatchKeyEvent`.
pub fn key_spec(key: &str) -> Option<KeySpec> {
    let (name, modifiers) = key
        .strip_prefix("Shift+")
        .map_or((key, 0), |rest| (rest, 8));
    let (key, code, virtual_key, down_type, text) = match name {
        "Escape" => ("Escape", "Escape", 27, "rawKeyDown", ""),
        "Tab" => ("Tab", "Tab", 9, "rawKeyDown", ""),
        "Enter" => ("Enter", "Enter", 13, "keyDown", "\r"),
        "ArrowLeft" => ("ArrowLeft", "ArrowLeft", 37, "rawKeyDown", ""),
        "ArrowRight" => ("ArrowRight", "ArrowRight", 39, "rawKeyDown", ""),
        _ => return None,
    };
    Some(KeySpec {
        key,
        code,
        virtual_key,
        modifiers,
        down_type,
        text,
    })
}

/// Maps a mouse action to its dispatch specification for `Input.dispatchMouseEvent`.
pub fn mouse_spec(kind: &str) -> Option<MouseSpec> {
    match kind {
        "pressed" => Some(MouseSpec {
            event_type: "mousePressed",
            button: "left",
            buttons: 1,
            clicks: 1,
        }),
        "moved" => Some(MouseSpec {
            event_type: "mouseMoved",
            button: "none",
            buttons: 0,
            clicks: 0,
        }),
        "released" => Some(MouseSpec {
            event_type: "mouseReleased",
            button: "left",
            buttons: 0,
            clicks: 1,
        }),
        _ => None,
    }
}

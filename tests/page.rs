//! The page of the real binary in a real browser, for what only a browser's engine shows:
//! where things lie and how big they are, the colours the theme resolves to, scrolling, and
//! the focus the keyboard moves with its ring. The rest of the page is tested in happy-dom
//! (client/src/**/*.test.ts).
//!
//! One browser and one ledger: the server starts on a free port with a throwaway database of
//! fictional services, and tests run in parallel (up to four concurrent `BrowserContext`s
//! inside that single browser), each on an isolated page in a window of 1280 by 720 in the
//! light. Set `CHROME_CDP_URL=ws://...` to reuse an already running `chrome-headless-shell`.
//! `cargo test --test page -- <words>` runs the tests whose titles hold any of the words;
//! `--skip <words>` leaves those out.
#![allow(clippy::unwrap_used)] // helpers outside #[test] fns
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post, put},
};
use serde_json::{Value, json};
use service_ledger::vaultwarden::{
    KdfConfig, SymmetricKey, decrypt_cipher_string, derive_master_key, encrypt_type2,
    stretch_master_key,
};
use std::{
    future::Future,
    pin::Pin,
    process::{Child, Command, ExitCode, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use browser::{Browser, Page, TRIES, free_port};

#[path = "support/browser.rs"]
mod browser;
#[path = "support/cdp.rs"]
mod cdp;

/// Maximum number of concurrent `BrowserContext`s sharing the single browser process.
const CONCURRENCY: usize = 4;

type Run = Pin<Box<dyn Future<Output = ()> + Send>>;
/// A test: its title, and what it does on the page and the ledger.
type Test = (&'static str, fn(Arc<Page>, Arc<Ledger>) -> Run);

macro_rules! test {
    ($title:literal, $test:ident) => {
        ($title, |page, ledger| Box::pin($test(page, ledger)))
    };
}

/// The tests, run concurrently across isolated `BrowserContext`s (up to `CONCURRENCY`).
const TESTS: &[Test] = &[
    test!(
        "1440x900: the list flows with the page",
        list_flows_1440x900
    ),
    test!("375x812: the list flows with the page", list_flows_375x812),
    test!("320x640: the list flows with the page", list_flows_320x640),
    test!(
        "375px: the address link is a 44px target",
        address_link_target
    ),
    test!("320px: the edit page does not spill sideways", edit_fits),
    test!(
        "keyboard reaches search, filters, cards and the address link with a visible ring",
        keyboard
    ),
    test!("theme choice overrides the OS and persists", theme),
    test!(
        "category filter, invalid URL fallback and category edit work at phone and desktop widths",
        category_filter_and_edit
    ),
    test!(
        "vaultwarden: list, detail, sync modal and linked delete modal fit in both themes",
        vaultwarden_ui_and_modals
    ),
    test!(
        "vaultwarden push: preview, exclusion, partial failure, empty and error states fit in both themes",
        vaultwarden_push_modal_flow
    ),
    test!(
        "vaultwarden links: triage suggested, unlinked services, unlinked vault items and push coverage",
        vaultwarden_links_modal_flow
    ),
];

/// The page's background in each theme.
const DARK: &str = "rgb(25, 25, 25)";
const LIGHT: &str = "rgb(250, 246, 239)";
const STATUSES: [&str; 3] = ["old", "unknown", "changed"];
const CATEGORIES: [&str; 11] = [
    "bank",
    "securities",
    "credit_card",
    "payment",
    "insurance",
    "utility",
    "government",
    "shopping",
    "dev",
    "web",
    "other",
];

/// The server binary on a free port, with a throwaway database of fictional services.
struct Ledger {
    server: Child,
    base: String,
    /// The id of the first service, `Example Service 001`.
    first: i64,
    _data: tempfile::TempDir,
}

impl Ledger {
    async fn start() -> Self {
        let data = tempfile::tempdir().unwrap();
        let http = reqwest::Client::new();
        let mut tries = 0..TRIES;
        // a port that was free may be taken by the time the server binds it
        let (server, base) = loop {
            assert!(tries.next().is_some(), "the server did not start");
            let port = free_port();
            let mut server = Command::new(env!("CARGO_BIN_EXE_service-ledger"))
                .env("PORT", port.to_string())
                .env("DB_PATH", data.path().join("ledger.db"))
                .env("LOG_LEVEL", "off")
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let base = format!("http://127.0.0.1:{port}");
            if answers(&http, &base, &mut server).await {
                break (server, base);
            }
            let _ = server.wait();
        };
        let mut ledger = Self {
            server,
            base,
            first: 0,
            _data: data,
        };
        for i in 1..=100 {
            let n = format!("{i:03}");
            let id = ledger
                .create(
                    &http,
                    json!({
                        "name": format!("Example Service {n}"),
                        "website_url": format!("https://service{n}.example/"),
                        "address_change_url": (i % 2 == 1)
                            .then(|| format!("https://service{n}.example/address")),
                        "address_status": STATUSES[i % 3],
                        "category": CATEGORIES[i % CATEGORIES.len()],
                        "change_method": if i % 4 == 0 { "phone_or_paper" } else { "member_page" },
                    }),
                )
                .await;
            if i == 1 {
                ledger.first = id;
            }
        }
        ledger
            .create(
                &http,
                json!({
                    "name": "Example 長い名前のサービス".repeat(8),
                    "address_status": "old",
                    "address_change_url": "https://long.example.net/address",
                }),
            )
            .await;
        ledger
    }

    /// Registers a service through the API and answers with its id.
    async fn create(&self, http: &reqwest::Client, fields: Value) -> i64 {
        let mut body = json!({"source": "page test fixture"});
        body.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let answer = http
            .post(self.url("/api/services"))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = answer.status();
        let said: Value = answer.json().await.unwrap();
        assert_eq!(status.as_u16(), 201, "{body} was not registered: {said}");
        said["id"].as_i64().unwrap()
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
}

impl Drop for Ledger {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

/// Waits until the server answers its health check. `false` when it ended instead.
async fn answers(http: &reqwest::Client, base: &str, server: &mut Child) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(answer) = http.get(format!("{base}/healthz")).send().await {
            return answer.status().is_success();
        }
        if server.try_wait().unwrap().is_some() {
            return false;
        }
        assert!(Instant::now() < deadline, "the server did not answer");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---- on the page ----

/// Clicks the element `element` (a JavaScript expression, given `args` as `arguments`) with
/// the mouse at its middle, once it is in sight and nothing else lies over that point.
async fn click(page: &Page, what: &str, element: &str, args: Value) {
    let script = format!(
        "const element = {element}; \
         if (!element) return null; \
         element.scrollIntoView({{block: 'nearest'}}); \
         const box = element.getBoundingClientRect(); \
         const x = box.left + box.width / 2, y = box.top + box.height / 2; \
         const hit = document.elementFromPoint(x, y); \
         return hit && element.contains(hit) ? [x, y] : null;"
    );
    let at = page
        .until(&format!("{what} can be clicked"), &script, args)
        .await;
    let (x, y) = (at[0].as_f64().unwrap(), at[1].as_f64().unwrap());
    page.mouse("moved", x, y).await;
    page.mouse("pressed", x, y).await;
    page.mouse("released", x, y).await;
}

/// Chooses `choice` in the theme window, opened from the menu.
async fn choose_theme(page: &Page, choice: &str) {
    click(
        page,
        "the menu",
        "document.querySelector('button[aria-label=\"メニュー\"]')",
        Value::Null,
    )
    .await;
    click(
        page,
        "テーマ設定",
        "[...document.querySelectorAll('nav button')].find((b) => b.textContent.trim() === 'テーマ設定')",
        Value::Null,
    )
    .await;
    click(
        page,
        choice,
        "[...document.querySelectorAll('[role=radio]')].find((r) => r.textContent.trim() === arguments[0])",
        json!(choice),
    )
    .await;
}

/// Waits until the page's background is `colour`.
async fn background(page: &Page, what: &str, colour: &str) {
    page.until(
        what,
        "return getComputedStyle(document.body).backgroundColor === arguments[0];",
        json!(colour),
    )
    .await;
}

// ---- the tests ----

/// Where the cards lie in the window, measured after they have all come.
const GEOMETRY: &str = "const cards = [...document.querySelectorAll('.card')] \
       .map((card) => card.getBoundingClientRect()); \
     const list = document.querySelector('.cards'); \
     return { \
       firstTop: cards[0].top, \
       visible: cards.filter((c) => c.top >= 48 && c.bottom <= innerHeight).length, \
       innerScroll: list.scrollHeight - list.clientHeight, \
       documentWidth: document.documentElement.scrollWidth, \
       background: getComputedStyle(document.body).backgroundColor, \
     };";

/// At `width` by `height` in both themes, the 101 cards lie in the page, which scrolls
/// as a whole: nothing spills sideways, the list does not scroll inside, the first cards
/// come within the budgets of DESIGN.md, and the background is the theme's.
async fn list_flows_at(page: &Page, ledger: &Ledger, width: u32, height: u32) {
    for theme in ["dark", "light"] {
        let look = format!("{width} {theme}");
        page.look(theme, width, height).await;
        page.open(&ledger.url("/")).await;
        page.until(
            &format!("{look}: 101 cards"),
            "return document.querySelectorAll('.card').length === 101;",
            Value::Null,
        )
        .await;
        let geometry = page.js(GEOMETRY, Value::Null).await;
        assert_eq!(
            geometry["documentWidth"],
            json!(width),
            "{look}: the page is wider than the window ({geometry})"
        );
        assert!(
            geometry["innerScroll"].as_f64().unwrap() <= 1.0,
            "{look}: the list scrolls inside ({geometry})"
        );
        // budgets measured with the header, search field and filters (DESIGN.md)
        let narrow = width == 320;
        assert!(
            geometry["firstTop"].as_f64().unwrap() <= if narrow { 260.0 } else { 210.0 },
            "{look}: the first card starts too low ({geometry})"
        );
        assert!(
            geometry["visible"].as_u64().unwrap() >= if narrow { 4 } else { 8 },
            "{look}: too few cards are wholly in sight ({geometry})"
        );
        assert_eq!(
            geometry["background"],
            json!(if theme == "dark" { DARK } else { LIGHT }),
            "{look}: the background is not the theme's"
        );
        page.wheel(f64::from(width) / 2.0, f64::from(height) / 2.0, 600.0)
            .await;
        page.until(
            &format!("{look}: the page scrolls with the wheel"),
            "return scrollY > 500;",
            Value::Null,
        )
        .await;
    }
}

async fn list_flows_1440x900(page: Arc<Page>, ledger: Arc<Ledger>) {
    list_flows_at(&page, &ledger, 1440, 900).await;
}

async fn list_flows_375x812(page: Arc<Page>, ledger: Arc<Ledger>) {
    list_flows_at(&page, &ledger, 375, 812).await;
}

async fn list_flows_320x640(page: Arc<Page>, ledger: Arc<Ledger>) {
    list_flows_at(&page, &ledger, 320, 640).await;
}

/// At 375px the link to a service's address page is a target 44px tall.
async fn address_link_target(page: Arc<Page>, ledger: Arc<Ledger>) {
    page.look("light", 375, 812).await;
    page.open(&ledger.url("/?q=service001")).await;
    let height = page
        .until(
            "the address link of Example Service 001",
            "const link = document.querySelector('.change-link'); \
             return link && link.getBoundingClientRect().height;",
            Value::Null,
        )
        .await;
    assert!(
        height.as_f64().unwrap() >= 44.0,
        "the address link is {height}px tall"
    );
}

/// At 320px the edit page of a service is no wider than the window.
async fn edit_fits(page: Arc<Page>, ledger: Arc<Ledger>) {
    page.look("light", 320, 640).await;
    page.open(&ledger.url(&format!("/services/{}", ledger.first)))
        .await;
    page.until(
        "the edit page of Example Service 001",
        "return document.querySelector('h1.sub-title')?.textContent.trim() === 'Example Service 001';",
        Value::Null,
    )
    .await;
    let width = page
        .js("return document.documentElement.scrollWidth;", Value::Null)
        .await;
    assert_eq!(
        width,
        json!(320),
        "the edit page is {width}px wide at 320px"
    );
}

/// Tab goes from the search field through the filters to the card and its address link, the
/// card showing a solid ring, and Enter on the card opens it.
async fn keyboard(page: Arc<Page>, ledger: Arc<Ledger>) {
    page.open(&ledger.url("/?q=service001")).await;
    page.until(
        "one card",
        "return document.querySelectorAll('.card').length === 1;",
        Value::Null,
    )
    .await;
    page.js(
        "document.querySelector('input[type=search]').focus();",
        Value::Null,
    )
    .await;
    page.key("Tab").await;
    page.until(
        "the focus is on the category select, with a solid ring",
        "const at = document.activeElement; \
         return at?.matches('#service-category') && getComputedStyle(at).outlineStyle === 'solid';",
        Value::Null,
    )
    .await;
    for expected in ["すべて", "旧住所", "不明", "変更済み"] {
        page.key("Tab").await;
        page.until(
            &format!("the focus is on {expected}"),
            "return document.activeElement?.textContent.includes(arguments[0]);",
            json!(expected),
        )
        .await;
    }
    page.key("Tab").await;
    page.until(
        "the focus is on the card, with a solid ring",
        "const at = document.activeElement; \
         return at?.matches('.card-main') && getComputedStyle(at).outlineStyle === 'solid';",
        Value::Null,
    )
    .await;
    page.key("Tab").await;
    page.until(
        "the focus is on the address link",
        "return document.activeElement?.matches('.change-link');",
        Value::Null,
    )
    .await;
    page.key("Shift+Tab").await;
    page.until(
        "the focus is back on the card",
        "return document.activeElement?.matches('.card-main');",
        Value::Null,
    )
    .await;
    page.key("Enter").await;
    page.until(
        "the card's page is open",
        "return /^\\/services\\/\\d+$/.test(location.pathname);",
        Value::Null,
    )
    .await;
}

/// Under a dark system, ライト makes the page light and stays after a reload, and 自動 follows
/// the system again.
async fn theme(page: Arc<Page>, ledger: Arc<Ledger>) {
    page.look("dark", 1280, 720).await;
    page.open(&ledger.url("/")).await;
    choose_theme(&page, "ライト").await;
    background(&page, "the page is light", LIGHT).await;
    page.key("Escape").await;
    page.open(&ledger.url("/")).await;
    page.until(
        "the light theme is kept after a reload",
        "return document.documentElement.dataset.theme === 'light';",
        Value::Null,
    )
    .await;
    choose_theme(&page, "自動").await;
    background(&page, "the page follows the dark system", DARK).await;
}

async fn check_category_viewports(
    page: &Page,
    ledger: &Ledger,
    shot_dir: Option<&std::path::Path>,
) {
    for theme in ["light", "dark"] {
        for (width, height) in [(1440, 900), (360, 800), (320, 640)] {
            let label = format!("{theme}-{width}x{height}");
            page.look(theme, width, height).await;
            page.open(&ledger.url("/")).await;
            page.until(
                &format!("{label}: full list loaded"),
                "return document.querySelectorAll('.card').length === 101;",
                Value::Null,
            )
            .await;
            let sw = page
                .js("return document.documentElement.scrollWidth;", Value::Null)
                .await;
            assert_eq!(sw, json!(width), "{label}: home overflows ({sw})");
            if let Some(dir) = shot_dir {
                page.screenshot(&dir.join(format!("home-{label}.png")))
                    .await;
            }

            page.open(&ledger.url("/?status=old&category=bank")).await;
            page.until(
                &format!("{label}: filtered bank+old list loaded"),
                "return document.querySelectorAll('.card').length > 0 \
                 && document.querySelector('#service-category')?.value === 'bank';",
                Value::Null,
            )
            .await;
            let sw_filtered = page
                .js("return document.documentElement.scrollWidth;", Value::Null)
                .await;
            assert_eq!(
                sw_filtered,
                json!(width),
                "{label}: filtered list overflows ({sw_filtered})"
            );
            if let Some(dir) = shot_dir {
                page.screenshot(&dir.join(format!("filtered-{label}.png")))
                    .await;
            }

            page.open(&ledger.url(&format!("/services/{}", ledger.first)))
                .await;
            page.until(
                &format!("{label}: edit page loaded with category select"),
                "return !!document.querySelector('select#category');",
                Value::Null,
            )
            .await;
            let sw_edit = page
                .js("return document.documentElement.scrollWidth;", Value::Null)
                .await;
            assert_eq!(sw_edit, json!(width), "{label}: edit overflows ({sw_edit})");
            if let Some(dir) = shot_dir {
                page.js(
                    "document.querySelector('select#category')?.scrollIntoView({block: 'center'});",
                    Value::Null,
                )
                .await;
                page.screenshot(&dir.join(format!("edit-{label}.png")))
                    .await;
            }
        }
    }
}

async fn check_category_edit_flow(page: &Page) {
    // Edit category on an isolated throwaway server so parallel tests never see extra rows.
    let edit_data = tempfile::tempdir().unwrap();
    let http = reqwest::Client::new();
    let mut tries = 0..TRIES;
    let (mut edit_server, edit_base) = loop {
        assert!(tries.next().is_some(), "isolated edit server did not start");
        let port = free_port();
        let mut child = Command::new(env!("CARGO_BIN_EXE_service-ledger"))
            .env("PORT", port.to_string())
            .env("DB_PATH", edit_data.path().join("edit.db"))
            .env("LOG_LEVEL", "off")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        if answers(&http, &base, &mut child).await {
            break (child, base);
        }
        let _ = child.wait();
    };
    let created: Value = http
        .post(format!("{edit_base}/api/services"))
        .json(&json!({
            "name": "Category Edit Target",
            "address_status": "old",
            "category": "other",
            "source": "page test fixture"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let created_id = created["id"].as_i64().unwrap();
    page.open(&format!("{edit_base}/services/{created_id}"))
        .await;
    page.until(
        "edit target loaded",
        "return document.querySelector('select#category')?.value === 'other';",
        Value::Null,
    )
    .await;
    page.js(
        "const sel = document.querySelector('select#category'); \
         sel.value = 'credit_card'; \
         sel.dispatchEvent(new Event('change', { bubbles: true }));",
        Value::Null,
    )
    .await;
    click(
        page,
        "save button",
        "document.querySelector('button.btn-primary')",
        Value::Null,
    )
    .await;
    page.until(
        "returned to list after saving category",
        "return location.pathname === '/' \
         && document.querySelector('.card .category-tag')?.textContent.trim() === 'クレジットカード';",
        Value::Null,
    )
    .await;
    let saved: Value = http
        .get(format!("{edit_base}/api/services/{created_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["category"], "credit_card", "category persisted");
    let _ = edit_server.kill();
    let _ = edit_server.wait();
}

/// Category filtering (alone and combined with status), invalid category fallback,
/// 0-hit display, and category editing work cleanly across light/dark and 360px/1440px.
async fn category_filter_and_edit(page: Arc<Page>, ledger: Arc<Ledger>) {
    let shot_dir = std::env::var_os("CAPTURE_SCREENSHOT_DIR").map(std::path::PathBuf::from);

    // Invalid category in URL falls back to all categories without error.
    page.look("light", 360, 800).await;
    page.open(&ledger.url("/?category=invalid_cat")).await;
    page.until(
        "invalid category falls back to 101 cards",
        "return document.querySelectorAll('.card').length === 101 \
         && document.querySelector('#service-category')?.value === '';",
        Value::Null,
    )
    .await;

    // Filter by category=bank and status=old via UI controls.
    page.js(
        "const sel = document.querySelector('#service-category'); \
         sel.value = 'bank'; \
         sel.dispatchEvent(new Event('change', { bubbles: true }));",
        Value::Null,
    )
    .await;
    page.until(
        "filtered to bank category",
        "const tags = [...document.querySelectorAll('.card .category-tag')]; \
         return location.search === '?category=bank' \
           && tags.length > 0 \
           && tags.every((t) => t.textContent.trim() === '銀行');",
        Value::Null,
    )
    .await;

    click(
        page.as_ref(),
        "old status chip",
        "[...document.querySelectorAll('.chip')].find((b) => b.textContent.includes('旧住所'))",
        Value::Null,
    )
    .await;
    page.until(
        "combined status=old and category=bank filter",
        "const cards = [...document.querySelectorAll('.card')]; \
         return location.search === '?status=old&category=bank' \
           && cards.length > 0 \
           && cards.every((c) => c.querySelector('.badge')?.textContent.trim() === '旧住所' \
             && c.querySelector('.category-tag')?.textContent.trim() === '銀行');",
        Value::Null,
    )
    .await;

    check_category_viewports(&page, &ledger, shot_dir.as_deref()).await;

    // 0-hit category + query shows the no-match message.
    page.look("light", 360, 800).await;
    page.open(&ledger.url("/?q=no-such-xyz&category=bank"))
        .await;
    page.until(
        "zero-hit state shown",
        "return document.querySelector('[role=status]')?.textContent.includes('一致するサービスがありません');",
        Value::Null,
    )
    .await;

    check_category_edit_flow(&page).await;
}

async fn start_vw_page_server(data: &tempfile::TempDir) -> (Child, String, i64) {
    let http = reqwest::Client::new();
    let mut tries = 0..TRIES;
    let (server, base) = loop {
        assert!(tries.next().is_some(), "the vw page server did not start");
        let port = free_port();
        let mut child = Command::new(env!("CARGO_BIN_EXE_service-ledger"))
            .env("PORT", port.to_string())
            .env("DB_PATH", data.path().join("vw-ledger.db"))
            .env("LOG_LEVEL", "off")
            .env("VAULTWARDEN_URL", "http://127.0.0.1:9")
            .env("VAULTWARDEN_PUBLIC_URL", "https://vault.sis.jp")
            .env("VAULTWARDEN_CLIENT_ID", "user.test")
            .env("VAULTWARDEN_CLIENT_SECRET", "secret.test")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        if answers(&http, &base, &mut child).await {
            break (child, base);
        }
        let _ = child.wait();
    };

    let create_svc = |body: Value| {
        let http = http.clone();
        let url = format!("{base}/api/services");
        async move {
            let resp = http.post(url).json(&body).send().await.unwrap();
            assert_eq!(resp.status().as_u16(), 201, "create service");
            resp.json::<Value>().await.unwrap()["id"].as_i64().unwrap()
        }
    };
    let confirmed_id = create_svc(json!({
        "name": "Example Mobile",
        "website_url": "https://www.example.com/",
        "address_change_url": "https://www.example.com/account/address",
        "address_status": "old",
        "change_method": "member_page",
        "source": "fixture"
    }))
    .await;
    let _unlinked_id = create_svc(json!({
        "name": "Example Water",
        "address_status": "changed",
        "change_method": "bulk",
        "source": "fixture"
    }))
    .await;

    let import_resp = http
        .post(format!("{base}/api/import/bitwarden"))
        .body(
            json!([
                {
                    "id": "11111111-2222-3333-4444-555555555555",
                    "name": "Example Mobile Account",
                    "uris": ["https://www.example.com/login"],
                    "type": "Login"
                },
                {
                    "id": "22222222-3333-4444-5555-666666666666",
                    "name": "サンプル電力",
                    "uris": [],
                    "type": "Login"
                }
            ])
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(import_resp.status().as_u16(), 200, "bitwarden import");

    let list_json: Value = http
        .get(format!("{base}/api/services?q=サンプル電力"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let power_id = list_json["services"][0]["id"].as_i64().unwrap();
    let patch_resp = http
        .patch(format!("{base}/api/services/{power_id}"))
        .json(&json!({"name": "株式会社サンプル電力"}))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_resp.status().as_u16(), 200, "rename power service");

    (server, base, confirmed_id)
}

async fn check_vw_list_and_sync_modal(
    page: &Page,
    base: &str,
    label: &str,
    width: u32,
    shot_dir: Option<&std::path::Path>,
) {
    page.open(&format!("{base}/")).await;
    page.until(
        &format!("{label}: vault links rendered on list"),
        "return document.querySelectorAll('.card').length === 3 \
         && document.querySelectorAll('.vault-link').length === 2;",
        Value::Null,
    )
    .await;
    let list_width = page
        .js("return document.documentElement.scrollWidth;", Value::Null)
        .await;
    assert_eq!(
        list_width,
        json!(width),
        "{label}: list overflows horizontally ({list_width})"
    );
    if let Some(dir) = shot_dir {
        page.screenshot(&dir.join(format!("list-{label}.png")))
            .await;
    }

    click(
        page,
        "menu button",
        "document.querySelector('button[aria-label=\"メニュー\"]')",
        Value::Null,
    )
    .await;
    click(
        page,
        "Vaultwarden 同期",
        "[...document.querySelectorAll('nav button')].find((b) => b.textContent.trim() === 'Vaultwarden 同期')",
        Value::Null,
    )
    .await;
    page.until(
        &format!("{label}: sync modal open"),
        "return !!document.querySelector('input#vault-master-password');",
        Value::Null,
    )
    .await;
    let sync_width = page
        .js("return document.documentElement.scrollWidth;", Value::Null)
        .await;
    assert_eq!(
        sync_width,
        json!(width),
        "{label}: sync modal overflows horizontally ({sync_width})"
    );
    if let Some(dir) = shot_dir {
        page.screenshot(&dir.join(format!("sync-modal-{label}.png")))
            .await;
    }
    page.key("Escape").await;
    page.until(
        &format!("{label}: sync modal closed"),
        "return !document.querySelector('[role=dialog]');",
        Value::Null,
    )
    .await;
}

async fn check_vw_detail_and_delete_modal(
    page: &Page,
    base: &str,
    confirmed_id: i64,
    label: &str,
    width: u32,
    shot_dir: Option<&std::path::Path>,
) {
    page.open(&format!("{base}/services/{confirmed_id}")).await;
    page.until(
        &format!("{label}: detail vault section rendered"),
        "return document.querySelector('.vault-section')?.textContent.includes('Example Mobile Account');",
        Value::Null,
    )
    .await;
    let detail_width = page
        .js("return document.documentElement.scrollWidth;", Value::Null)
        .await;
    assert_eq!(
        detail_width,
        json!(width),
        "{label}: detail overflows horizontally ({detail_width})"
    );
    if let Some(dir) = shot_dir {
        page.js(
            "document.querySelector('.vault-section')?.scrollIntoView({block: 'center'});",
            Value::Null,
        )
        .await;
        page.screenshot(&dir.join(format!("detail-{label}.png")))
            .await;
    }

    click(
        page,
        "delete button",
        "[...document.querySelectorAll('button')].find((b) => b.textContent.trim() === '削除')",
        Value::Null,
    )
    .await;
    page.until(
        &format!("{label}: linked delete modal open"),
        "const d = document.querySelector('[role=dialog]'); \
         return d && d.textContent.includes('Example Mobile Account') && !!d.querySelector('input[type=checkbox]');",
        Value::Null,
    )
    .await;
    let delete_width = page
        .js("return document.documentElement.scrollWidth;", Value::Null)
        .await;
    assert_eq!(
        delete_width,
        json!(width),
        "{label}: delete modal overflows horizontally ({delete_width})"
    );
    if let Some(dir) = shot_dir {
        page.screenshot(&dir.join(format!("delete-modal-{label}.png")))
            .await;
    }
    page.key("Escape").await;
}

/// Vaultwarden UI: list badges & links, detail Vaultwarden section, Sync modal, and Linked Delete
/// modal fit without horizontal overflow at 1440px, 375px and 320px in both light and dark themes.
async fn vaultwarden_ui_and_modals(page: Arc<Page>, _shared: Arc<Ledger>) {
    let data = tempfile::tempdir().unwrap();
    let (mut server, base, confirmed_id) = start_vw_page_server(&data).await;
    let shot_dir = std::env::var_os("CAPTURE_SCREENSHOT_DIR").map(std::path::PathBuf::from);

    for theme in ["light", "dark"] {
        for (width, height) in [(1440, 900), (375, 812), (320, 640)] {
            let label = format!("{theme}-{width}x{height}");
            page.look(theme, width, height).await;
            check_vw_list_and_sync_modal(&page, &base, &label, width, shot_dir.as_deref()).await;
            check_vw_detail_and_delete_modal(
                &page,
                &base,
                confirmed_id,
                &label,
                width,
                shot_dir.as_deref(),
            )
            .await;
        }
    }

    let _ = server.kill();
    let _ = server.wait();
}

#[derive(Clone)]
struct PageMockVw {
    user_id: String,
    enc_user_key: String,
    folders: Arc<Mutex<Vec<Value>>>,
    deleted_folders: Arc<Mutex<Vec<String>>>,
    ciphers: Arc<Mutex<Vec<Value>>>,
    fail_cipher_id: String,
}

impl PageMockVw {
    fn user_key() -> SymmetricKey {
        SymmetricKey {
            enc: [0x51; 32],
            mac: Some([0x62; 32]),
        }
    }

    fn enc(text: &str) -> String {
        encrypt_type2(text.as_bytes(), &[0x0b; 16], &Self::user_key())
    }

    fn new() -> Self {
        let kdf = KdfConfig::Pbkdf2Sha256 { iterations: 1000 };
        let master = derive_master_key("page-pw", "page@example.com", kdf).unwrap();
        let stretched = stretch_master_key(&master);
        let uk = Self::user_key();
        let mut raw = Vec::with_capacity(64);
        raw.extend_from_slice(&uk.enc);
        raw.extend_from_slice(&uk.mac.unwrap());
        let enc_user_key = encrypt_type2(&raw, &[0x01; 16], &stretched);
        let mut ciphers = vec![
            json!({
                "id": "page-bank-1",
                "type": 1,
                "folderId": null,
                "organizationId": null,
                "name": Self::enc("alpha-bank.example"),
                "login": {"uris": [{"uri": Self::enc("https://alpha-bank.example/login")}]},
                "deletedDate": null
            }),
            json!({
                "id": "page-card-1",
                "type": 3,
                "folderId": null,
                "organizationId": null,
                "name": Self::enc("Old Example Card"),
                "card": {"number": Self::enc("4111")},
                "deletedDate": null
            }),
            json!({
                "id": "page-fail-1",
                "type": 1,
                "folderId": null,
                "organizationId": null,
                "name": Self::enc("unstable-sec.example"),
                "login": {"uris": [{"uri": Self::enc("https://unstable-sec.example")}]},
                "deletedDate": null
            }),
            json!({
                "id": "page-same-1",
                "type": 1,
                "folderId": "page-folder-bank",
                "organizationId": null,
                "name": Self::enc("整理済み銀行"),
                "login": {"uris": [{"uri": Self::enc("https://ready-bank.example")}]},
                "deletedDate": null
            }),
            json!({
                "id": "page-other-1",
                "type": 1,
                "folderId": null,
                "organizationId": null,
                "name": Self::enc("未分類メモ"),
                "login": {"uris": [{"uri": Self::enc("https://other-memo.example")}]},
                "deletedDate": null
            }),
            json!({
                "id": "page-custom-1",
                "type": 1,
                "folderId": "page-folder-custom",
                "organizationId": null,
                "name": Self::enc("個人管理銀行"),
                "login": {"uris": [{"uri": Self::enc("https://custom-bank.example")}]},
                "deletedDate": null
            }),
        ];
        // Add extra items so the preview diff list exceeds the modal viewport height
        // and verifies the sticky apply footer remains immediately visible without scrolling.
        for i in 1..=16 {
            ciphers.push(json!({
                "id": format!("page-extra-{i}"),
                "type": 1,
                "folderId": null,
                "organizationId": null,
                "name": Self::enc(&format!("extra-{i}.example")),
                "login": {"uris": [{"uri": Self::enc(&format!("https://extra-{i}.example/login"))}]},
                "deletedDate": null
            }));
        }
        Self {
            user_id: "page-user-uuid-1".into(),
            enc_user_key,
            folders: Arc::new(Mutex::new(vec![
                json!({
                    "id": "page-folder-bank",
                    "name": Self::enc("銀行")
                }),
                json!({
                    "id": "page-folder-custom",
                    "name": Self::enc("個人フォルダ")
                }),
            ])),
            deleted_folders: Arc::new(Mutex::new(Vec::new())),
            ciphers: Arc::new(Mutex::new(ciphers)),
            fail_cipher_id: "page-fail-1".into(),
        }
    }

    async fn start(self) -> String {
        let router = Router::new()
            .route(
                "/identity/connect/token",
                post(|State(s): State<Self>| async move {
                    Json(json!({
                        "access_token": "page-token",
                        "Kdf": 0,
                        "KdfIterations": 1000,
                        "Key": s.enc_user_key,
                    }))
                }),
            )
            .route(
                "/api/sync",
                get(|State(s): State<Self>| async move {
                    let folders = s.folders.lock().unwrap().clone();
                    let ciphers = s.ciphers.lock().unwrap().clone();
                    Json(json!({
                        "profile": {
                            "id": s.user_id,
                            "email": "page@example.com",
                            "key": s.enc_user_key,
                            "organizations": [],
                        },
                        "folders": folders,
                        "ciphers": ciphers,
                    }))
                }),
            )
            .route(
                "/api/folders",
                post(|State(s): State<Self>, Json(body): Json<Value>| async move {
                    let mut folders = s.folders.lock().unwrap();
                    let id = format!("page-folder-new-{}", folders.len() + 1);
                    let created = json!({"id": id, "name": body["name"]});
                    folders.push(created.clone());
                    (StatusCode::OK, Json(created))
                }),
            )
            .route(
                "/api/folders/{id}",
                delete(|State(s): State<Self>, Path(id): Path<String>| async move {
                    s.folders
                        .lock()
                        .unwrap()
                        .retain(|f| f["id"].as_str() != Some(id.as_str()));
                    s.deleted_folders.lock().unwrap().push(id);
                    StatusCode::OK
                }),
            )
            .route(
                "/api/ciphers/{id}",
                put(
                    |State(s): State<Self>, Path(id): Path<String>, Json(body): Json<Value>| async move {
                        if body.get("encryptedFor").and_then(Value::as_str)
                            != Some(s.user_id.as_str())
                        {
                            return (
                                StatusCode::UNPROCESSABLE_ENTITY,
                                Json(json!({"error": "missing encryptedFor"})),
                            );
                        }
                        if id == s.fail_cipher_id {
                            return (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(json!({"error": "forced"})),
                            );
                        }
                        let mut ciphers = s.ciphers.lock().unwrap();
                        if let Some(existing) = ciphers
                            .iter_mut()
                            .find(|c| c["id"].as_str() == Some(id.as_str()))
                            && let (Some(eo), Some(bo)) = (existing.as_object_mut(), body.as_object())
                        {
                            for (k, v) in bo {
                                eo.insert(k.clone(), v.clone());
                            }
                        }
                        (StatusCode::OK, Json(body))
                    },
                ),
            )
            .with_state(self);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }
}

async fn start_push_page_server(data: &tempfile::TempDir, vw_url: &str) -> (Child, String) {
    let http = reqwest::Client::new();
    let mut tries = 0..TRIES;
    let (server, base) = loop {
        assert!(tries.next().is_some(), "push page server did not start");
        let port = free_port();
        let mut child = Command::new(env!("CARGO_BIN_EXE_service-ledger"))
            .env("PORT", port.to_string())
            .env("DB_PATH", data.path().join("push-ledger.db"))
            .env("LOG_LEVEL", "off")
            .env("VAULTWARDEN_URL", vw_url)
            .env("VAULTWARDEN_PUBLIC_URL", "https://vault.sis.jp")
            .env("VAULTWARDEN_CLIENT_ID", "user.page")
            .env("VAULTWARDEN_CLIENT_SECRET", "secret.page")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        if answers(&http, &base, &mut child).await {
            break (child, base);
        }
        let _ = child.wait();
    };
    (server, base)
}

async fn seed_push_services(base: &str) {
    let http = reqwest::Client::new();
    let mut seeds = vec![
        json!({"name": "アルファ銀行", "website_url": "https://alpha-bank.example", "category": "bank", "source": "fixture"}),
        json!({"name": "サンプルカード", "category": "credit_card", "source": "fixture"}),
        json!({"name": "テスト証券", "website_url": "https://unstable-sec.example", "category": "securities", "source": "fixture"}),
        json!({"name": "整理済み銀行", "website_url": "https://ready-bank.example", "category": "bank", "source": "fixture"}),
        json!({"name": "未分類メモ", "website_url": "https://other-memo.example", "category": "other", "source": "fixture"}),
        json!({"name": "個人管理銀行", "website_url": "https://custom-bank.example", "category": "bank", "source": "fixture"}),
    ];
    for i in 1..=16 {
        seeds.push(json!({
            "name": format!("サンプルサービス {i:02}"),
            "website_url": format!("https://extra-{i}.example"),
            "category": "web",
            "source": "fixture"
        }));
    }
    for body in seeds {
        let resp = http
            .post(format!("{base}/api/services"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 201, "create service");
    }
    let sync = http
        .post(format!("{base}/api/vaultwarden/sync"))
        .json(&json!({"master_password": "page-pw"}))
        .send()
        .await
        .unwrap();
    assert_eq!(sync.status().as_u16(), 200, "initial vw sync");
    let list: Value = http
        .get(format!("{base}/api/services?q=サンプルカード"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let card_id = list["services"][0]["id"].as_i64().unwrap();
    let confirm = http
        .put(format!(
            "{base}/api/services/{card_id}/vault-links/page-card-1"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(confirm.status().as_u16(), 200, "confirm card link");
}

async fn open_push_modal(page: &Page, base: &str) {
    page.open(&format!("{base}/")).await;
    click(
        page,
        "menu button",
        "document.querySelector('button[aria-label=\"メニュー\"]')",
        Value::Null,
    )
    .await;
    click(
        page,
        "Vaultwarden へ反映",
        "[...document.querySelectorAll('nav button')].find((b) => b.textContent.trim() === 'Vaultwarden へ反映')",
        Value::Null,
    )
    .await;
    page.until(
        "push modal open",
        "return !!document.querySelector('[role=dialog][aria-label=\"Vaultwarden へ反映\"]');",
        Value::Null,
    )
    .await;
}

async fn assert_modal_fits(page: &Page, width: u32, label: &str) {
    let geom = page
        .js(
            "const m = document.querySelector('[role=dialog]'); \
             return { doc: document.documentElement.scrollWidth, modalScroll: m?.scrollWidth ?? 0, modalClient: m?.clientWidth ?? 0 };",
            Value::Null,
        )
        .await;
    assert_eq!(geom["doc"], json!(width), "{label}: doc overflows ({geom})");
    assert!(
        geom["modalScroll"].as_u64().unwrap() <= geom["modalClient"].as_u64().unwrap() + 1,
        "{label}: modal overflows horizontally ({geom})"
    );
}

async fn enter_push_password_and_preview(page: &Page, pw: &str) {
    page.until(
        "push password input ready",
        "return !!document.querySelector('input#vault-push-password');",
        Value::Null,
    )
    .await;
    page.js(
        "const el = document.querySelector('input#vault-push-password'); \
         const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set; \
         setter.call(el, arguments[0]); \
         el.dispatchEvent(new Event('input', { bubbles: true }));",
        json!(pw),
    )
    .await;
    click(
        page,
        "preview button",
        "[...document.querySelectorAll('[role=dialog] button')].find((b) => b.textContent.includes('プレビューを取得'))",
        Value::Null,
    )
    .await;
}

async fn check_push_preview_viewports(page: &Page, base: &str, shot_dir: Option<&std::path::Path>) {
    for (theme, width, height) in [
        ("light", 1440, 900),
        ("dark", 1440, 900),
        ("light", 360, 800),
        ("dark", 360, 800),
        ("light", 320, 640),
        ("dark", 320, 640),
    ] {
        let label = format!("{theme}-{width}x{height}");
        page.look(theme, width, height).await;
        open_push_modal(page, base).await;
        page.until(
            &format!("{label}: form protection checkboxes rendered"),
            "const d = document.querySelector('[role=dialog]'); \
             return !!document.querySelector('input#vault-push-password') \
             && d?.textContent.includes('「その他」はフォルダ対象外') \
             && d?.textContent.includes('既存フォルダは上書きしない');",
            Value::Null,
        )
        .await;
        assert_modal_fits(page, width, &format!("form-{label}")).await;
        if let Some(dir) = shot_dir
            && width == 360
        {
            page.screenshot(&dir.join(format!("push-form-{label}.png")))
                .await;
        }
        enter_push_password_and_preview(page, "page-pw").await;
        page.until(
            &format!("{label}: preview items rendered"),
            "const d = document.querySelector('[role=dialog]'); \
             return document.querySelectorAll('.diff-item').length === 19 \
             && d?.textContent.includes('19 件を反映する') \
             && d?.textContent.includes('「その他」はフォルダ対象外') \
             && d?.textContent.includes('既存フォルダは上書きしない') \
             && d?.textContent.includes('これはプレビューです（未反映）');",
            Value::Null,
        )
        .await;
        assert_modal_fits(page, width, &format!("preview-{label}")).await;
        // Sticky apply button must be visible inside the modal viewport on a single row without scrolling.
        let btn_geom = page
            .js(
                "const m = document.querySelector('[role=dialog]'); \
                 const apply = [...m.querySelectorAll('button')].find((el) => el.textContent.includes('19 件を反映する')); \
                 const back = [...m.querySelectorAll('button')].find((el) => el.textContent.trim() === '条件に戻る'); \
                 const mr = m.getBoundingClientRect(); \
                 const ar = apply.getBoundingClientRect(); \
                 const br = back.getBoundingClientRect(); \
                 return { mTop: mr.top, mBottom: mr.bottom, aTop: ar.top, aBottom: ar.bottom, bTop: br.top, scrollTop: m.scrollTop, scrollHeight: m.scrollHeight, clientHeight: m.clientHeight };",
                Value::Null,
            )
            .await;
        let m_top = btn_geom["mTop"].as_f64().unwrap();
        let m_bottom = btn_geom["mBottom"].as_f64().unwrap();
        let a_top = btn_geom["aTop"].as_f64().unwrap();
        let a_bottom = btn_geom["aBottom"].as_f64().unwrap();
        let b_top = btn_geom["bTop"].as_f64().unwrap();
        assert!(
            btn_geom["scrollHeight"].as_u64().unwrap() > btn_geom["clientHeight"].as_u64().unwrap(),
            "preview-{label}: modal list must actually overflow vertically to exercise sticky footer ({btn_geom})"
        );
        assert_eq!(
            btn_geom["scrollTop"].as_u64().unwrap(),
            0,
            "preview-{label}: checked before scrolling ({btn_geom})"
        );
        assert!(
            a_top >= m_top - 1.0 && a_bottom <= m_bottom + 1.0,
            "preview-{label}: sticky apply button not visible inside modal viewport ({btn_geom})"
        );
        assert!(
            (a_top - b_top).abs() <= 1.0,
            "preview-{label}: sticky footer buttons must stay on a single row ({btn_geom})"
        );
        if let Some(dir) = shot_dir {
            page.screenshot(&dir.join(format!("push-preview-{label}.png")))
                .await;
        }
    }
}

async fn check_push_protection_toggles(page: &Page) {
    // Toggle protection options live in preview: disabling both adds other + custom-folder items.
    click(
        page,
        "skip other checkbox",
        "[...document.querySelectorAll('[role=dialog] label')].find((l) => l.textContent.includes('「その他」はフォルダ対象外'))?.querySelector('input[type=checkbox]')",
        Value::Null,
    )
    .await;
    page.until(
        "other item added to preview",
        "const d = document.querySelector('[role=dialog]'); \
         return document.querySelectorAll('.diff-item').length === 20 \
         && d?.textContent.includes('20 件を反映する') \
         && d?.textContent.includes('その他');",
        Value::Null,
    )
    .await;
    click(
        page,
        "preserve existing folder checkbox",
        "[...document.querySelectorAll('[role=dialog] label')].find((l) => l.textContent.includes('既存フォルダは上書きしない'))?.querySelector('input[type=checkbox]')",
        Value::Null,
    )
    .await;
    page.until(
        "custom-folder item added to preview",
        "return document.querySelectorAll('.diff-item').length === 21 \
         && document.querySelector('[role=dialog]')?.textContent.includes('21 件を反映する');",
        Value::Null,
    )
    .await;
    // Re-enable both protections before applying.
    click(
        page,
        "re-enable skip other checkbox",
        "[...document.querySelectorAll('[role=dialog] label')].find((l) => l.textContent.includes('「その他」はフォルダ対象外'))?.querySelector('input[type=checkbox]')",
        Value::Null,
    )
    .await;
    click(
        page,
        "re-enable preserve existing folder checkbox",
        "[...document.querySelectorAll('[role=dialog] label')].find((l) => l.textContent.includes('既存フォルダは上書きしない'))?.querySelector('input[type=checkbox]')",
        Value::Null,
    )
    .await;
    page.until(
        "protection restored to 19 items",
        "return document.querySelectorAll('.diff-item').length === 19;",
        Value::Null,
    )
    .await;
}

async fn check_push_apply_and_escape(
    page: &Page,
    base: &str,
    mock_vw: &PageMockVw,
    shot_dir: Option<&std::path::Path>,
) {
    page.look("light", 1440, 900).await;
    open_push_modal(page, base).await;
    enter_push_password_and_preview(page, "page-pw").await;
    page.until(
        "preview ready for apply",
        "return document.querySelectorAll('.diff-item').length === 19;",
        Value::Null,
    )
    .await;
    check_push_protection_toggles(page).await;
    click(
        page,
        "exclude card checkbox",
        "[...document.querySelectorAll('.diff-item')].find((li) => li.textContent.includes('サンプルカード'))?.querySelector('input[type=checkbox]')",
        Value::Null,
    )
    .await;
    page.until(
        "apply button count updated to 18",
        "return document.querySelector('[role=dialog]')?.textContent.includes('18 件を反映する');",
        Value::Null,
    )
    .await;
    click(
        page,
        "apply button",
        "[...document.querySelectorAll('[role=dialog] button')].find((b) => b.textContent.includes('18 件を反映する'))",
        Value::Null,
    )
    .await;
    page.until(
        "partial failure result shown",
        "const text = document.querySelector('[role=dialog]')?.textContent ?? ''; \
         return text.includes('反映完了:') && text.includes('更新 17 件') && text.includes('テスト証券');",
        Value::Null,
    )
    .await;
    // Verify failed category folder ("証券") was rolled back and does not remain in mock Vaultwarden.
    let remaining_names: Vec<String> = mock_vw
        .folders
        .lock()
        .unwrap()
        .iter()
        .map(|f| {
            String::from_utf8(
                decrypt_cipher_string(f["name"].as_str().unwrap(), &PageMockVw::user_key())
                    .unwrap(),
            )
            .unwrap()
        })
        .collect();
    assert!(
        !remaining_names.contains(&"証券".to_owned()),
        "failed category folder 証券 must be rolled back: {remaining_names:?}"
    );
    assert!(
        !remaining_names.contains(&"その他".to_owned()),
        "protected other category folder must not be created: {remaining_names:?}"
    );
    assert!(
        remaining_names.contains(&"Web".to_owned()),
        "succeeded category folder Web must remain: {remaining_names:?}"
    );
    assert_eq!(
        mock_vw.deleted_folders.lock().unwrap().len(),
        1,
        "exactly one empty folder rolled back via DELETE /api/folders/{{id}}"
    );
    assert_modal_fits(page, 1440, "result-light-1440").await;
    if let Some(dir) = shot_dir {
        page.screenshot(&dir.join("push-result-light-1440x900.png"))
            .await;
    }

    page.look("dark", 360, 800).await;
    assert_modal_fits(page, 360, "result-dark-360").await;
    if let Some(dir) = shot_dir {
        page.screenshot(&dir.join("push-result-dark-360x800.png"))
            .await;
    }

    page.key("Escape").await;
    page.until(
        "push modal closed and focus returned",
        "return !document.querySelector('[role=dialog]') \
         && document.activeElement?.getAttribute('aria-label') === 'メニュー';",
        Value::Null,
    )
    .await;
}

/// Real-browser E2E for Vaultwarden push modal: unconfigured, empty (0 links), auth error,
/// preview across light/dark & 320/360/1440px, exclusion toggle, and partial-failure apply result.
async fn vaultwarden_push_modal_flow(page: Arc<Page>, shared: Arc<Ledger>) {
    let shot_dir = std::env::var_os("CAPTURE_SCREENSHOT_DIR").map(std::path::PathBuf::from);

    // 1. Unconfigured state (shared ledger has no VAULTWARDEN_* env).
    page.look("dark", 360, 800).await;
    open_push_modal(&page, &shared.base).await;
    page.until(
        "unconfigured notice shown",
        "return document.querySelector('[role=dialog]')?.textContent.includes('設定されていません');",
        Value::Null,
    )
    .await;
    assert_modal_fits(&page, 360, "unconfigured-dark-360").await;
    if let Some(dir) = &shot_dir {
        page.screenshot(&dir.join("push-unconfigured-dark-360x800.png"))
            .await;
    }

    // 2. Configured server with 0 confirmed links -> empty state.
    let mock_vw = PageMockVw::new();
    let vw_url = mock_vw.clone().start().await;
    let data = tempfile::tempdir().unwrap();
    let (mut server, base) = start_push_page_server(&data, &vw_url).await;

    page.look("light", 360, 800).await;
    open_push_modal(&page, &base).await;
    page.until(
        "zero confirmed links notice shown",
        "return document.querySelector('[role=dialog]')?.textContent.includes('確定リンク済みの Vaultwarden アイテムがありません');",
        Value::Null,
    )
    .await;
    assert_modal_fits(&page, 360, "empty-light-360").await;
    if let Some(dir) = &shot_dir {
        page.screenshot(&dir.join("push-empty-light-360x800.png"))
            .await;
    }

    // 3. Seed services + sync, test auth error state.
    seed_push_services(&base).await;
    open_push_modal(&page, &base).await;
    enter_push_password_and_preview(&page, "wrong-pw").await;
    page.until(
        "auth error alert shown",
        "return document.querySelector('[role=alert]')?.textContent.includes('マスターパスワード');",
        Value::Null,
    )
    .await;
    assert_modal_fits(&page, 360, "auth-error-light-360").await;
    if let Some(dir) = &shot_dir {
        page.screenshot(&dir.join("push-error-light-360x800.png"))
            .await;
    }

    check_push_preview_viewports(&page, &base, shot_dir.as_deref()).await;
    check_push_apply_and_escape(&page, &base, &mock_vw, shot_dir.as_deref()).await;

    let _ = server.kill();
    let _ = server.wait();
}

async fn open_links_modal(page: &Page, base: &str) {
    page.open(&format!("{base}/")).await;
    click(
        page,
        "menu button",
        "document.querySelector('button[aria-label=\"メニュー\"]')",
        Value::Null,
    )
    .await;
    click(
        page,
        "Vaultwarden 紐付け整理",
        "[...document.querySelectorAll('nav button')].find((b) => b.textContent.trim() === 'Vaultwarden 紐付け整理')",
        Value::Null,
    )
    .await;
    page.until(
        "links modal open",
        "return !!document.querySelector('[role=dialog][aria-label=\"Vaultwarden 紐付け整理\"]');",
        Value::Null,
    )
    .await;
}

async fn seed_triage_dataset(base: &str) {
    let http = reqwest::Client::new();
    let services = [
        json!({
            "name": "確定済み銀行",
            "website_url": "https://confirmed-triage-bank.example",
            "address_status": "changed",
            "category": "bank",
            "source": "fixture"
        }),
        json!({
            "name": "株式会社サンプル電力",
            "address_status": "old",
            "category": "utility",
            "source": "fixture"
        }),
        json!({
            "name": "テストガス株式会社",
            "address_status": "unknown",
            "category": "utility",
            "source": "fixture"
        }),
        json!({
            "name": "未リンク銀行",
            "website_url": "https://unlinked-bank.example",
            "address_status": "old",
            "category": "bank",
            "source": "fixture"
        }),
        json!({
            "name": "未リンクショップ",
            "website_url": "https://unlinked-shop.example",
            "address_status": "unknown",
            "category": "shopping",
            "source": "fixture"
        }),
    ];
    for body in services {
        let resp = http
            .post(format!("{base}/api/services"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 201, "create triage service");
    }
    let sync = http
        .post(format!("{base}/api/vaultwarden/sync"))
        .json(&json!({"master_password": "page-pw"}))
        .send()
        .await
        .unwrap();
    assert_eq!(sync.status().as_u16(), 200, "triage initial sync");
}

async fn check_triage_unsynced_screenshots(
    page: &Page,
    base: &str,
    shot_dir: Option<&std::path::Path>,
) {
    for (theme, width, height) in [("light", 375, 812), ("dark", 375, 812), ("light", 320, 640)] {
        let label = format!("{theme}-{width}x{height}");
        page.look(theme, width, height).await;
        open_links_modal(page, base).await;
        page.until(
            &format!("unsynced notice ({label})"),
            "const text = document.querySelector('[role=dialog]')?.textContent ?? ''; \
             return text.includes('まだ同期されていません') && text.includes('Vaultwarden 同期');",
            Value::Null,
        )
        .await;
        assert_modal_fits(page, width, &format!("links-unsynced-{label}")).await;
        if let Some(dir) = shot_dir {
            page.screenshot(&dir.join(format!("links-unsynced-{label}.png")))
                .await;
        }
    }
}

async fn check_triage_viewports_and_tabs(
    page: &Page,
    base: &str,
    shot_dir: Option<&std::path::Path>,
) {
    for (theme, width, height) in [
        ("light", 1440, 900),
        ("dark", 1440, 900),
        ("light", 375, 812),
        ("dark", 375, 812),
        ("light", 320, 640),
        ("dark", 320, 640),
    ] {
        let label = format!("{theme}-{width}x{height}");
        page.look(theme, width, height).await;
        open_links_modal(page, base).await;

        // Tab 1: Suggested links
        page.until(
            &format!("suggested links rendered ({label})"),
            "const text = document.querySelector('[role=dialog]')?.textContent ?? ''; \
             return text.includes('株式会社サンプル電力') && text.includes('テストガス株式会社');",
            Value::Null,
        )
        .await;
        assert_modal_fits(page, width, &format!("links-suggested-{label}")).await;
        if let Some(dir) = shot_dir {
            page.screenshot(&dir.join(format!("links-suggested-{label}.png")))
                .await;
        }

        // Tab 2: Unlinked services
        click(
            page,
            "unlinked services tab",
            "document.querySelector('#tab-unlinked-services')",
            Value::Null,
        )
        .await;
        page.until(
            &format!("unlinked services rendered ({label})"),
            "const text = document.querySelector('[role=dialog]')?.textContent ?? ''; \
             return text.includes('未リンク銀行') && text.includes('未リンクショップ');",
            Value::Null,
        )
        .await;
        assert_modal_fits(page, width, &format!("links-unlinked-services-{label}")).await;
        if let Some(dir) = shot_dir {
            page.screenshot(&dir.join(format!("links-unlinked-services-{label}.png")))
                .await;
        }

        // Tab 3: Unlinked Vault items (non-service items excluded by default)
        click(
            page,
            "unlinked vault tab",
            "document.querySelector('#tab-unlinked-vault')",
            Value::Null,
        )
        .await;
        page.until(
            &format!("unlinked vault items rendered ({label})"),
            "const text = document.querySelector('[role=dialog]')?.textContent ?? ''; \
             return text.includes('Mizuho Direct Portal') \
               && text.includes('除外 2 件') \
               && !text.includes('Home Router') \
               && !text.includes('GitHub Personal Access Token');",
            Value::Null,
        )
        .await;
        assert_modal_fits(page, width, &format!("links-unlinked-vault-{label}")).await;
        if let Some(dir) = shot_dir {
            page.screenshot(&dir.join(format!("links-unlinked-vault-{label}.png")))
                .await;
        }
    }
}

async fn check_triage_unlinked_service_linking(page: &Page, shot_dir: Option<&std::path::Path>) {
    // Filter unlinked services by 金融・生活インフラ, open inline picker, link & unlink pair op
    page.until(
        "unlinked services loaded",
        "return document.querySelector('[role=dialog]')?.textContent.includes('未リンク銀行');",
        Value::Null,
    )
    .await;
    page.js(
        "const sel = document.querySelector('#triage-unlinked-cat'); \
         sel.value = 'group:essential'; \
         sel.dispatchEvent(new Event('change', { bubbles: true }));",
        Value::Null,
    )
    .await;
    page.until(
        "essential filter leaves only 未リンク銀行",
        "const text = document.querySelector('[role=dialog]')?.textContent ?? ''; \
         return text.includes('未リンク銀行') && !text.includes('未リンクショップ');",
        Value::Null,
    )
    .await;
    click(
        page,
        "expand inline vault picker",
        "[...document.querySelectorAll('[role=dialog] button')].find((b) => b.textContent.trim() === '紐付け先を選ぶ')",
        Value::Null,
    )
    .await;
    page.until(
        "inline vault picker lists Mizuho Direct Portal",
        "return document.querySelector('.inline-picker')?.textContent.includes('Mizuho Direct Portal');",
        Value::Null,
    )
    .await;
    assert_modal_fits(page, 1440, "links-picker-light-1440").await;
    if let Some(dir) = shot_dir {
        page.screenshot(&dir.join("links-picker-light-1440x900.png"))
            .await;
    }

    // Link, then unlink (pair op), then re-link for push preview verification
    click(
        page,
        "link Mizuho Direct Portal",
        "[...document.querySelectorAll('.picker-row')].find((r) => r.textContent.includes('Mizuho Direct Portal'))?.querySelector('button')",
        Value::Null,
    )
    .await;
    page.until(
        "manual link confirmed on row",
        "return document.querySelector('[role=dialog]')?.textContent.includes('確定リンク 2 件') \
           && document.querySelector('[role=dialog]')?.textContent.includes('紐付け済み');",
        Value::Null,
    )
    .await;
    click(
        page,
        "unlink manual link",
        "[...document.querySelectorAll('.item-actions button')].find((b) => b.textContent.trim() === '解除')",
        Value::Null,
    )
    .await;
    page.until(
        "unlink restored count to 1",
        "return document.querySelector('[role=dialog]')?.textContent.includes('確定リンク 1 件');",
        Value::Null,
    )
    .await;
    click(
        page,
        "re-open inline vault picker",
        "[...document.querySelectorAll('[role=dialog] button')].find((b) => b.textContent.trim() === '紐付け先を選ぶ')",
        Value::Null,
    )
    .await;
    page.until(
        "picker ready again",
        "return document.querySelector('.inline-picker')?.textContent.includes('Mizuho Direct Portal');",
        Value::Null,
    )
    .await;
    click(
        page,
        "re-link Mizuho Direct Portal",
        "[...document.querySelectorAll('.picker-row')].find((r) => r.textContent.includes('Mizuho Direct Portal'))?.querySelector('button')",
        Value::Null,
    )
    .await;
    page.until(
        "manual link confirmed again",
        "return document.querySelector('[role=dialog]')?.textContent.includes('確定リンク 2 件');",
        Value::Null,
    )
    .await;
}

async fn check_triage_suggested_resolution_and_push(
    page: &Page,
    shot_dir: Option<&std::path::Path>,
) {
    // Switch back to Suggested tab: confirm サンプル電力 and reject テストガス -> empty state
    click(
        page,
        "suggested tab",
        "document.querySelector('#tab-suggested')",
        Value::Null,
    )
    .await;
    page.until(
        "suggested list shown again",
        "return document.querySelector('[role=dialog]')?.textContent.includes('株式会社サンプル電力');",
        Value::Null,
    )
    .await;
    click(
        page,
        "confirm power suggestion",
        "[...document.querySelectorAll('.item-card')].find((c) => c.textContent.includes('株式会社サンプル電力'))?.querySelectorAll('.item-actions button')[0]",
        Value::Null,
    )
    .await;
    page.until(
        "confirmed count updated to 3",
        "return document.querySelector('[role=dialog]')?.textContent.includes('確定リンク 3 件');",
        Value::Null,
    )
    .await;
    click(
        page,
        "reject gas suggestion",
        "[...document.querySelectorAll('.item-card')].find((c) => c.textContent.includes('テストガス株式会社'))?.querySelectorAll('.item-actions button')[1]",
        Value::Null,
    )
    .await;
    page.until(
        "empty suggested state shown",
        "return document.querySelector('[role=dialog]')?.textContent.includes('推論候補のリンクはありません。');",
        Value::Null,
    )
    .await;
    if let Some(dir) = shot_dir {
        page.screenshot(&dir.join("links-empty-light-1440x900.png"))
            .await;
        page.look("dark", 375, 812).await;
        assert_modal_fits(page, 375, "links-empty-dark-375").await;
        page.screenshot(&dir.join("links-empty-dark-375x812.png"))
            .await;
        page.look("light", 1440, 900).await;
    }

    // Proceed directly to Vaultwarden push modal -> verify confirmed_link_count=3 and preview targets
    click(
        page,
        "proceed to Vaultwarden push",
        "[...document.querySelectorAll('[role=dialog] button')].find((b) => b.textContent.trim() === 'Vaultwarden へ反映')",
        Value::Null,
    )
    .await;
    page.until(
        "push modal opened with confirmed_link_count 3",
        "const d = document.querySelector('[role=dialog][aria-label=\"Vaultwarden へ反映\"]'); \
         return !!d && d.textContent.includes('確定リンク 3 件');",
        Value::Null,
    )
    .await;
    enter_push_password_and_preview(page, "page-pw").await;
    page.until(
        "push preview includes newly confirmed suggestion and manual link",
        "const text = document.querySelector('[role=dialog]')?.textContent ?? ''; \
         return text.includes('株式会社サンプル電力') && text.includes('未リンク銀行');",
        Value::Null,
    )
    .await;

    // Escape closes modal and returns focus to menu button
    page.key("Escape").await;
    page.until(
        "modal closed and focus returned to menu",
        "return !document.querySelector('[role=dialog]') \
         && document.activeElement?.getAttribute('aria-label') === 'メニュー';",
        Value::Null,
    )
    .await;
}

async fn check_triage_interactions_and_push_coverage(
    page: &Page,
    base: &str,
    shot_dir: Option<&std::path::Path>,
) {
    page.look("light", 1440, 900).await;
    open_links_modal(page, base).await;
    page.until(
        "suggested tab ready",
        "return document.querySelector('[role=dialog]')?.textContent.includes('株式会社サンプル電力');",
        Value::Null,
    )
    .await;

    // Keyboard tab navigation & visible focus ring
    page.js(
        "document.querySelector('#tab-suggested').focus();",
        Value::Null,
    )
    .await;
    page.key("ArrowRight").await;
    page.until(
        "ArrowRight moved focus to unlinked-services tab with solid ring",
        "const at = document.activeElement; \
         return at?.id === 'tab-unlinked-services' \
           && at.getAttribute('aria-selected') === 'true' \
           && getComputedStyle(at).outlineStyle === 'solid';",
        Value::Null,
    )
    .await;

    check_triage_unlinked_service_linking(page, shot_dir).await;
    check_triage_suggested_resolution_and_push(page, shot_dir).await;
}

/// Real-browser E2E for Vaultwarden link triage modal: unsynced state, suggested 1-click confirm/reject,
/// unlinked services essential filter + manual link/unlink, unlinked Vault non-service filtering,
/// empty state, keyboard focus, light/dark 320/375/1440px, and immediate push coverage update.
async fn vaultwarden_links_modal_flow(page: Arc<Page>, _shared: Arc<Ledger>) {
    let shot_dir = std::env::var_os("CAPTURE_SCREENSHOT_DIR").map(std::path::PathBuf::from);
    let mock_vw = PageMockVw::new();
    *mock_vw.ciphers.lock().unwrap() = vec![
        json!({
            "id": "triage-vw-confirmed-1",
            "type": 1,
            "folderId": null,
            "organizationId": null,
            "name": PageMockVw::enc("confirmed-triage-bank.example"),
            "login": {"uris": [{"uri": PageMockVw::enc("https://confirmed-triage-bank.example/login")}]},
            "deletedDate": null
        }),
        json!({
            "id": "triage-vw-suggested-power",
            "type": 1,
            "folderId": null,
            "organizationId": null,
            "name": PageMockVw::enc("サンプル電力"),
            "login": {"uris": []},
            "deletedDate": null
        }),
        json!({
            "id": "triage-vw-suggested-gas",
            "type": 1,
            "folderId": null,
            "organizationId": null,
            "name": PageMockVw::enc("テストガス"),
            "login": {"uris": []},
            "deletedDate": null
        }),
        json!({
            "id": "triage-vw-unlinked-bank",
            "type": 1,
            "folderId": null,
            "organizationId": null,
            "name": PageMockVw::enc("Mizuho Direct Portal"),
            "login": {"uris": [{"uri": PageMockVw::enc("https://direct.example-bank.co.jp")}]},
            "deletedDate": null
        }),
        json!({
            "id": "triage-vw-nonservice-ip",
            "type": 1,
            "folderId": null,
            "organizationId": null,
            "name": PageMockVw::enc("Home Router"),
            "login": {"uris": [{"uri": PageMockVw::enc("http://192.168.1.1")}]},
            "deletedDate": null
        }),
        json!({
            "id": "triage-vw-nonservice-token",
            "type": 1,
            "folderId": null,
            "organizationId": null,
            "name": PageMockVw::enc("GitHub Personal Access Token"),
            "login": {"uris": [{"uri": PageMockVw::enc("https://github.com/settings/tokens")}]},
            "deletedDate": null
        }),
    ];
    let vw_url = mock_vw.start().await;
    let data = tempfile::tempdir().unwrap();
    let (mut server, base) = start_push_page_server(&data, &vw_url).await;

    check_triage_unsynced_screenshots(&page, &base, shot_dir.as_deref()).await;
    seed_triage_dataset(&base).await;
    check_triage_viewports_and_tabs(&page, &base, shot_dir.as_deref()).await;
    check_triage_interactions_and_push_coverage(&page, &base, shot_dir.as_deref()).await;

    let _ = server.kill();
    let _ = server.wait();
}

// ---- running them ----

/// Which tests a run takes, as `cargo test` passes its words on: titles that hold any of the
/// words (all, when there are none), and none that hold a word after `--skip`; with
/// `--exact`, a word is a whole title. Other options are left alone.
fn chosen(args: &[String]) -> impl Fn(&str) -> bool {
    let mut words = Vec::new();
    let mut skipped = Vec::new();
    let mut exact = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--skip" => skipped.extend(args.next().cloned()),
            "--exact" => exact = true,
            option if option.starts_with('-') => {}
            word => words.push(word.to_owned()),
        }
    }
    move |title: &str| {
        let holds = |word: &String| {
            if exact {
                title == word
            } else {
                title.contains(word.as_str())
            }
        };
        (words.is_empty() || words.iter().any(holds)) && !skipped.iter().any(holds)
    }
}

/// What a panic said.
fn said(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|&said| said.to_owned()))
        .unwrap_or_default()
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let chosen = chosen(&args);
    let tests: Vec<&Test> = TESTS.iter().filter(|test| chosen(test.0)).collect();
    if args.iter().any(|arg| arg == "--list") {
        for (title, _) in &tests {
            println!("{title}: test");
        }
        return ExitCode::SUCCESS;
    }
    println!("\nrunning {} tests", tests.len());
    if tests.is_empty() {
        return ExitCode::SUCCESS;
    }
    let began = Instant::now();
    let (ledger, browser) = tokio::join!(Ledger::start(), Browser::start());
    let ledger = Arc::new(ledger);
    let browser = Arc::new(browser);
    let limit = Arc::new(Semaphore::new(CONCURRENCY));

    let mut handles = Vec::with_capacity(tests.len());
    for &(title, test) in &tests {
        let ledger = Arc::clone(&ledger);
        let browser = Arc::clone(&browser);
        let limit = Arc::clone(&limit);
        handles.push(tokio::spawn(async move {
            let _permit = limit.acquire_owned().await.unwrap();
            let page = Arc::new(browser.new_page().await);
            // each test begins in an isolated BrowserContext on the server's origin,
            // in a window of 1280 by 720 in the light
            page.open(&ledger.url("/healthz")).await;
            page.look("light", 1280, 720).await;
            let started = Instant::now();
            let ran = tokio::spawn(test(Arc::clone(&page), Arc::clone(&ledger))).await;
            let took = started.elapsed().as_secs_f64();
            page.close().await;
            (title, ran, took)
        }));
    }

    let mut failed = Vec::new();
    for handle in handles {
        let (title, ran, took) = handle.await.unwrap();
        match ran {
            Ok(()) => println!("test {title} ... ok ({took:.2}s)"),
            Err(error) => {
                println!("test {title} ... FAILED: {}", said(&*error.into_panic()));
                failed.push(title);
            }
        }
    }
    Arc::try_unwrap(browser).ok().unwrap().close().await;
    drop(ledger);
    let seconds = began.elapsed().as_secs_f64();
    let count = tests.len();
    if failed.is_empty() {
        println!("\ntest result: ok. {count} passed; 0 failed; finished in {seconds:.2}s\n");
        ExitCode::SUCCESS
    } else {
        println!("\nfailures:");
        for title in &failed {
            println!("    {title}");
        }
        println!(
            "\ntest result: FAILED. {} passed; {} failed; finished in {seconds:.2}s\n",
            count - failed.len(),
            failed.len()
        );
        ExitCode::from(101)
    }
}

//! 前端靜態檔案。
//!
//! 只打包 `frontend/public/`：它的上一層有 `node_modules/`、`package.json` 與 TypeScript 原始碼，
//! 這些絕不能被打包或對外提供。`public/js/` 是 `tsc` 的輸出，release 建置前必須先執行
//! `npm --prefix frontend run build`。
//!
//! 開發時（debug）rust-embed 在執行時從磁碟讀取，搭配 `npm run watch` 自動重新編譯，
//! 改了 TypeScript 重新整理瀏覽器即可；release 時檔案編譯進執行檔，部署只需要一個檔案。
//!
//! 快取與壓縮：
//! - 回應帶有 ETag（檔案內容的 SHA-256，release 時 rust-embed 在編譯時就算好）。瀏覽器每次都會
//!   向伺服器確認（`Cache-Control: no-cache`），檔案沒有改變時只回 304，不用重新下載
//! - 瀏覽器接受 gzip 時送壓縮過的內容。每個檔案在第一次被請求時壓縮一次，之後直接用記住的結果：
//!   執行檔裡不用多放一份壓縮過的檔案，建置流程也不用改
//!
//! 前端路由使用網址的 `#` 部分（例如 `/#/folder/12`），不會送到伺服器，
//! 所以這裡不需要「找不到就回 index.html」，打錯的路徑會誠實地得到 404。

use std::{
    borrow::Cow,
    collections::HashMap,
    io::Write,
    sync::{LazyLock, Mutex},
};

use axum::{
    Router,
    body::Bytes,
    extract::{Path, Request},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use flate2::{Compression, write::GzEncoder};
use rust_embed::Embed;

use super::state::AppState;

#[derive(Embed)]
#[folder = "frontend/public/"]
struct Asset;

/// 原始內容的 SHA-256 → 壓縮過的內容；None 代表壓縮後沒有明顯變小，直接送原檔。
/// 以內容為鍵：release 時只會有打包進來的那些檔案；debug 時改過的檔案雜湊不同，會重新壓縮
static GZIPPED: LazyLock<Mutex<HashMap<[u8; 32], Option<Bytes>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 頁面的內容安全政策：只允許本站的資源。
/// 沒有 CDN、沒有行內腳本與樣式，才能使用這份最嚴格的規則。
const CONTENT_SECURITY_POLICY: &str = concat!(
    "default-src 'self'; ",
    "script-src 'self'; ",
    "style-src 'self'; ",
    "img-src 'self' blob:; ",
    "connect-src 'self'; ",
    "object-src 'none'; ",
    "base-uri 'none'; ",
    "frame-ancestors 'none'; ",
    "form-action 'self'"
);

/// 關閉的瀏覽器功能（Permissions-Policy）：`()` 代表任何來源都不能使用
const PERMISSIONS_POLICY: &str =
    "camera=(), microphone=(), geolocation=(), payment=(), usb=(), serial=(), bluetooth=()";

/// 前端靜態檔案的路由。所有回應（包含 404、405）都會經過 `security_headers`。
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(root_handler))
        // 分享連結的網頁：與首頁相同，前端依網址顯示分享的內容
        .route("/s/{token}", get(root_handler))
        .route("/{*path}", get(asset_handler))
        .layer(middleware::from_fn(security_headers))
}

async fn root_handler(request: HeaderMap) -> Response {
    serve_asset("index.html", &request).await
}

async fn asset_handler(Path(path): Path<String>, request: HeaderMap) -> Response {
    serve_asset(&path, &request).await
}

/// 由 rust-embed 取得檔案。路徑已被 axum 做過百分比解碼，可能包含 `..`；
/// release 時只有固定的檔案清單，debug 時依賴 rust-embed 的路徑檢查，
/// `path_traversal_is_rejected` 測試在 debug 模式下驗證這一點。
async fn serve_asset(path: &str, request: &HeaderMap) -> Response {
    let Some(content) = Asset::get(path) else {
        return (StatusCode::NOT_FOUND, "404 Not Found").into_response();
    };
    let hash = content.metadata.sha256_hash();
    let etag = etag(&hash);
    let mut response = if not_modified(request, &etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let data = match content.data {
            Cow::Borrowed(data) => Bytes::from_static(data),
            Cow::Owned(data) => Bytes::from(data),
        };
        let gzip = if accepts_gzip(request) {
            gzipped(hash, data.clone()).await
        } else {
            None
        };
        let mut response = match gzip {
            Some(gzip) => {
                let mut response = gzip.into_response();
                response
                    .headers_mut()
                    .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
                response
            }
            None => data.into_response(),
        };
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(mime.as_ref()).expect("mime type is ascii"),
        );
        response
    };
    let headers = response.headers_mut();
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).expect("ETag is ascii"),
    );
    // 同一個網址可能送出壓縮或沒壓縮的內容，瀏覽器與代理伺服器的快取要分開存
    headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    response
}

/// 弱 ETag（`W/`）：壓縮與沒壓縮的內容位元組不同，但代表同一個檔案
fn etag(hash: &[u8; 32]) -> String {
    let hex: String = hash[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("W/\"{hex}\"")
}

/// 瀏覽器帶來的 If-None-Match 是否包含這個 ETag：比較時不管 `W/`（弱比較），`*` 代表任何版本
fn not_modified(request: &HeaderMap, etag: &str) -> bool {
    let ours = etag.strip_prefix("W/").unwrap_or(etag);
    request
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == ours)
}

/// 瀏覽器是否接受 gzip。Accept-Encoding 有列出 gzip 就看它，沒有的話看 `*`；`q=0` 代表不接受
fn accepts_gzip(request: &HeaderMap) -> bool {
    let mut gzip = None;
    let mut any = None;
    for item in request
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
    {
        let mut parts = item.split(';').map(str::trim);
        let name = parts.next().unwrap_or_default();
        let refused = parts.any(|param| {
            param.split_once('=').is_some_and(|(key, q)| {
                key.trim().eq_ignore_ascii_case("q")
                    && q.trim().parse::<f32>().is_ok_and(|q| q <= 0.0)
            })
        });
        if name.eq_ignore_ascii_case("gzip") {
            gzip = Some(!refused);
        } else if name == "*" {
            any = Some(!refused);
        }
    }
    gzip.or(any).unwrap_or(false)
}

/// 壓縮過的內容；不值得壓縮時是 None。同樣的內容只在第一次用到時壓縮一次
async fn gzipped(hash: [u8; 32], data: Bytes) -> Option<Bytes> {
    if let Ok(cache) = GZIPPED.lock()
        && let Some(gzip) = cache.get(&hash)
    {
        return gzip.clone();
    }
    // pdf.js 這類比較大的檔案要壓縮幾十毫秒，不能卡住處理其他請求的執行緒
    let gzip = tokio::task::spawn_blocking(move || gzip(&data))
        .await
        .ok()?;
    if let Ok(mut cache) = GZIPPED.lock() {
        cache.insert(hash, gzip.clone());
    }
    gzip
}

/// 用 gzip 壓縮。沒有小一成以上的（例如本來就壓縮過的格式）不值得，回傳 None
fn gzip(data: &[u8]) -> Option<Bytes> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).ok()?;
    let gzip = encoder.finish().ok()?;
    (gzip.len() * 10 < data.len() * 9).then(|| Bytes::from(gzip))
}

/// 為所有靜態檔案的回應加上安全 header。
///
/// 寫成 middleware 而不是寫在 `serve_asset` 裡：404 與 405 也會被涵蓋，
/// 新增任何靜態路由也不可能漏掉。
async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();

    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    // 禁止猜測類型；也讓瀏覽器拒絕執行 MIME 不是 JavaScript 的腳本
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // 不能用 no-referrer：依 Fetch 規範，那會讓同源的 POST 等請求帶上 `Origin: null`，
    // 被 CSRF 檢查擋下。same-origin 讓同源請求照常帶 Origin，跨站時不透露網址。
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    // 其他網站用 window.open 開啟本站時，無法透過 window.opener 操作本站的頁面
    headers.insert(
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );
    // 本站的檔案只給本站的頁面使用：其他網站不能用 <script>、<img> 載入它們
    // （防範 Spectre 這類旁路攻擊讀到內容）
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    // 頁面只載入明確允許被嵌入的資源。ManorCloud 只用本站的資源（CSP 也是如此），
    // 不受影響；搭配上面兩個標頭，頁面在瀏覽器中與其他網站完全隔離
    headers.insert(
        HeaderName::from_static("cross-origin-embedder-policy"),
        HeaderValue::from_static("require-corp"),
    );
    // ManorCloud 用不到的瀏覽器功能一律關閉：就算頁面被注入了腳本，也無法開啟相機、麥克風等。
    // 複製到剪貼簿與全螢幕預覽要用到，不在清單中
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static(PERMISSIONS_POLICY),
    );
    // 每次都向伺服器確認，更新程式後不會卡在舊版的 JS；沒有改變的檔案靠 ETag 只回 304
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));

    response
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::super::test_support::{MIB, TestApp, empty_request, request};
    use axum::{
        body::Body,
        http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
    };
    use sqlx::SqlitePool;

    fn header_str(headers: &HeaderMap, name: header::HeaderName) -> &str {
        headers.get(name).unwrap().to_str().unwrap()
    }

    fn get(uri: &str, headers: &[(header::HeaderName, &str)]) -> Request<Body> {
        let mut builder = request(Method::GET, uri, None);
        for (name, value) in headers {
            builder = builder.header(name, *value);
        }
        builder.body(Body::empty()).unwrap()
    }

    fn gunzip(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(data)
            .read_to_end(&mut out)
            .unwrap();
        out
    }

    #[sqlx::test]
    async fn unchanged_files_are_not_sent_again(pool: SqlitePool) {
        let t = TestApp::new(pool, MIB).await;
        let (status, headers, body) = t.send(get("/js/main.js", &[])).await;
        assert_eq!(status, StatusCode::OK);
        let etag = header_str(&headers, header::ETAG).to_owned();
        assert!(etag.starts_with("W/\""), "{etag}");

        // 瀏覽器帶著上次的 ETag 來確認：沒有改變就只回 304，不送內容
        let strong = etag.trim_start_matches("W/");
        let list = format!("\"other\", {etag}");
        for tag in [etag.as_str(), strong, list.as_str(), "*"] {
            let (status, headers, body) = t
                .send(get("/js/main.js", &[(header::IF_NONE_MATCH, tag)]))
                .await;
            assert_eq!(status, StatusCode::NOT_MODIFIED, "{tag}");
            assert!(body.is_empty(), "{tag}");
            assert_eq!(header_str(&headers, header::ETAG), etag);
            assert_eq!(header_str(&headers, header::CACHE_CONTROL), "no-cache");
            assert_page_headers(&headers);
        }

        // 檔案改變了（ETag 不同）：照常送出
        let (status, _, again) = t
            .send(get("/js/main.js", &[(header::IF_NONE_MATCH, "W/\"0123\"")]))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(again, body);
        // 每個檔案有自己的 ETag
        let (_, css, _) = t.send(get("/css/app.css", &[])).await;
        assert_ne!(header_str(&css, header::ETAG), etag);
    }

    #[sqlx::test]
    async fn files_are_gzipped_when_the_browser_accepts_it(pool: SqlitePool) {
        let t = TestApp::new(pool, MIB).await;
        let (_, plain_headers, plain) = t.send(get("/js/main.js", &[])).await;
        assert!(plain_headers.get(header::CONTENT_ENCODING).is_none());
        assert_eq!(header_str(&plain_headers, header::VARY), "accept-encoding");

        // 兩次：第一次壓縮，第二次用記住的結果
        for _ in 0..2 {
            let (status, headers, body) = t
                .send(get(
                    "/js/main.js",
                    &[(header::ACCEPT_ENCODING, "gzip, deflate, br, zstd")],
                ))
                .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(header_str(&headers, header::CONTENT_ENCODING), "gzip");
            assert_eq!(header_str(&headers, header::VARY), "accept-encoding");
            assert!(header_str(&headers, header::CONTENT_TYPE).contains("javascript"));
            assert_eq!(
                header_str(&headers, header::ETAG),
                header_str(&plain_headers, header::ETAG)
            );
            assert!(body.len() < plain.len());
            assert_eq!(gunzip(&body), plain);
        }

        // 不接受 gzip 的就送原檔
        for accept in ["gzip;q=0", "identity", "br", "gzip;q=0, *"] {
            let (_, headers, body) = t
                .send(get("/js/main.js", &[(header::ACCEPT_ENCODING, accept)]))
                .await;
            assert!(headers.get(header::CONTENT_ENCODING).is_none(), "{accept}");
            assert_eq!(body, plain, "{accept}");
        }
    }

    #[test]
    fn accept_encoding_is_read_the_way_browsers_mean_it() {
        let accepts = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::ACCEPT_ENCODING,
                HeaderValue::from_str(value).unwrap(),
            );
            super::accepts_gzip(&headers)
        };
        for value in [
            "gzip",
            "GZIP",
            "gzip, deflate, br, zstd",
            "br;q=1.0, gzip;q=0.5",
            " gzip ; q=1",
            "*",
        ] {
            assert!(accepts(value), "{value}");
        }
        for value in [
            "",
            "identity",
            "deflate, br",
            "gzip;q=0",
            "gzip; q=0.000",
            "*;q=0",
            "gzip;q=0, *",
        ] {
            assert!(!accepts(value), "{value}");
        }
        assert!(!super::accepts_gzip(&HeaderMap::new()));
    }

    #[test]
    fn only_content_that_gets_smaller_is_gzipped() {
        let text = "ManorCloud ".repeat(1000);
        let gzip = super::gzip(text.as_bytes()).unwrap();
        assert_eq!(gunzip(&gzip), text.as_bytes());

        // 隨機的內容就像已經壓縮過的格式，壓不小
        let mut random = [0u8; 4096];
        getrandom::fill(&mut random).unwrap();
        assert!(super::gzip(&random).is_none());
        assert!(super::gzip(b"").is_none());
    }

    fn assert_page_headers(headers: &HeaderMap) {
        let csp = header_str(headers, header::CONTENT_SECURITY_POLICY);
        assert!(csp.contains("script-src 'self'"), "{csp}");
        assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
        assert!(!csp.contains("unsafe-inline"), "{csp}");
        assert_eq!(
            header_str(headers, header::X_CONTENT_TYPE_OPTIONS),
            "nosniff"
        );
        assert_eq!(header_str(headers, header::REFERRER_POLICY), "same-origin");
        for (name, value) in [
            ("cross-origin-opener-policy", "same-origin"),
            ("cross-origin-resource-policy", "same-origin"),
            ("cross-origin-embedder-policy", "require-corp"),
        ] {
            assert_eq!(headers[name], value, "{name}");
        }
        let permissions = headers["permissions-policy"].to_str().unwrap();
        assert!(permissions.contains("camera=()"), "{permissions}");
    }

    #[sqlx::test]
    async fn index_has_security_headers(pool: SqlitePool) {
        let t = TestApp::new(pool, MIB).await;

        let (status, headers, _) = t.send(empty_request(Method::GET, "/", None)).await;

        assert_eq!(status, StatusCode::OK);
        assert!(header_str(&headers, header::CONTENT_TYPE).starts_with("text/html"));
        assert_page_headers(&headers);
    }

    /// 也守住「忘記先編譯前端」：public/js/main.js 是 tsc 的輸出，
    /// 沒有先執行 `npm run build` 時這個測試會失敗，而不是默默出貨一個沒有前端的版本。
    #[sqlx::test]
    async fn javascript_is_served_with_javascript_mime(pool: SqlitePool) {
        let t = TestApp::new(pool, MIB).await;

        let (status, headers, _) = t
            .send(empty_request(Method::GET, "/js/main.js", None))
            .await;

        assert_eq!(
            status,
            StatusCode::OK,
            "/js/main.js not found: run npm run build in frontend/ first"
        );
        // nosniff 之下，MIME 不是 JavaScript 的腳本會被瀏覽器拒絕執行
        assert!(header_str(&headers, header::CONTENT_TYPE).contains("javascript"));
    }

    #[sqlx::test]
    async fn not_found_also_has_security_headers(pool: SqlitePool) {
        let t = TestApp::new(pool, MIB).await;

        let (status, headers, _) = t.send(empty_request(Method::GET, "/nope.js", None)).await;

        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_page_headers(&headers);
    }

    /// debug 模式下 rust-embed 從磁碟讀取，這裡驗證它不會跳出 frontend/public/。
    /// 上一層就有真實存在的 package.json、tsconfig.json 與 TypeScript 原始碼，
    /// 如果這個測試失敗，代表開發環境存在路徑穿越，請立刻停下來處理。
    #[sqlx::test]
    async fn path_traversal_is_rejected(pool: SqlitePool) {
        let t = TestApp::new(pool, MIB).await;

        for uri in [
            "/%2e%2e/package.json",
            "/%2e%2e/tsconfig.json",
            "/%2e%2e/src/main.ts",
            "/..%2fpackage.json",
            "/%2e%2e%2fpackage.json",
            "/js/%2e%2e/%2e%2e/package.json",
            "/%2e%2e/%2e%2e/Cargo.toml",
        ] {
            let (status, _, body) = t.send(empty_request(Method::GET, uri, None)).await;
            let body = String::from_utf8_lossy(&body);

            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
            assert!(!body.contains("manorcloud"), "{uri} 讀到了不該讀的檔案");
        }
    }

    #[sqlx::test]
    async fn api_routes_are_not_affected(pool: SqlitePool) {
        let t = TestApp::new(pool, MIB).await;

        let (status, headers, _) = t.send(empty_request(Method::GET, "/api/me", None)).await;

        // 頁面的 CSP 只套在靜態檔案上，API 回應不受影響
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(headers.get(header::CONTENT_SECURITY_POLICY).is_none());
    }
}

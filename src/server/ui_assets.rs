use super::{UI_ASSETS, api_status};
use rouille::{
    Request, Response, ResponseBody,
    content_encoding::{self, Encoding},
};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, collections::HashMap, sync::OnceLock};

const MIN_COMPRESSIBLE_BYTES: usize = 512;
const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const STATIC_CACHE_CONTROL: &str = "public, max-age=3600";
const NO_STORE_CACHE_CONTROL: &str = "no-cache, no-store, must-revalidate";

pub(super) struct EmbeddedUiAssets(pub(super) &'static [(&'static str, &'static [u8])]);

pub(super) struct EmbeddedUiFile(&'static [u8]);

impl EmbeddedUiFile {
    pub(super) const fn contents(&self) -> &'static [u8] {
        self.0
    }
}

impl EmbeddedUiAssets {
    pub(super) fn get_file(&self, path: &str) -> Option<EmbeddedUiFile> {
        self.0
            .binary_search_by_key(&path, |&(key, _)| key)
            .ok()
            .map(|index| EmbeddedUiFile(self.0[index].1))
    }
}

struct CachedUiAsset {
    content_type: &'static str,
    raw: &'static [u8],
    etag_identity: String,
    etag_br: String,
    etag_gzip: String,
    compressible: bool,
    br: OnceLock<Option<Box<[u8]>>>,
    gzip: OnceLock<Option<Box<[u8]>>>,
}

impl CachedUiAsset {
    fn new(path: &str, raw: &'static [u8]) -> Self {
        let content_type = path
            .rsplit_once('.')
            .map_or("application/octet-stream", |(_, ext)| {
                rouille::extension_to_mime(ext)
            });
        let hash = etag_digest(raw);
        Self {
            content_type,
            raw,
            etag_identity: format!("\"{hash}\""),
            etag_br: format!("\"{hash}-br\""),
            etag_gzip: format!("\"{hash}-gzip\""),
            compressible: raw.len() >= MIN_COMPRESSIBLE_BYTES && is_compressible_mime(content_type),
            br: OnceLock::new(),
            gzip: OnceLock::new(),
        }
    }

    fn compressed(&'static self, encoding: Encoding) -> Option<&'static [u8]> {
        let slot = match encoding {
            Encoding::Brotli => &self.br,
            Encoding::Gzip => &self.gzip,
        };
        slot.get_or_init(|| {
            let encoded = content_encoding::compress_bytes(encoding, self.raw);
            (encoded.len() < self.raw.len()).then(|| encoded.into_boxed_slice())
        })
        .as_deref()
    }

    fn select_representation(
        &'static self,
        request: &Request,
    ) -> (Option<&'static str>, &'static [u8], &'static str) {
        if self.compressible
            && let Some(encoding) = content_encoding::preferred_encoding(request)
            && let Some(bytes) = self.compressed(encoding)
        {
            let etag = match encoding {
                Encoding::Brotli => self.etag_br.as_str(),
                Encoding::Gzip => self.etag_gzip.as_str(),
            };
            return (Some(encoding.as_header_value()), bytes, etag);
        }
        (None, self.raw, self.etag_identity.as_str())
    }
}

static UI_ASSET_INDEX: OnceLock<HashMap<&'static str, CachedUiAsset>> = OnceLock::new();

pub(super) fn serve(request: &Request) -> Response {
    if request.method() != "GET" {
        return api_status(404, "not found");
    }

    let raw_url = request.raw_url();
    let raw_path = raw_url.split_once('?').map_or(raw_url, |(path, _)| path);
    let decoded_path;
    let path = if raw_path.as_bytes().contains(&b'%') {
        decoded_path = request.url();
        decoded_path.as_str()
    } else {
        raw_path
    };
    let key = path.trim_start_matches('/');
    let index = asset_index();
    if let Some(asset) = index.get(key) {
        if is_no_store_asset(key) {
            return build_response(request, asset, NO_STORE_CACHE_CONTROL, false).with_no_cache();
        }
        let cache_control = if key.starts_with("_app/immutable/") {
            IMMUTABLE_CACHE_CONTROL
        } else {
            STATIC_CACHE_CONTROL
        };
        return build_response(request, asset, cache_control, true);
    }

    if key.starts_with("_app/") {
        return Response::empty_404().with_no_cache();
    }
    if matches!(
        key,
        "api" | "logs" | "logs/snapshot" | "recording-coverage" | "reporting"
    ) || key.starts_with("api/")
        || key.starts_with("reporting/")
    {
        return api_status(404, "not found");
    }

    let document = index
        .get("index.html")
        .expect("the compiled UI must include index.html");
    build_response(request, document, NO_STORE_CACHE_CONTROL, false).with_no_cache()
}

fn is_no_store_asset(key: &str) -> bool {
    matches!(key, "index.html" | "_app/version.json")
}

fn build_response(
    request: &Request,
    asset: &'static CachedUiAsset,
    cache_control: &'static str,
    allow_etag: bool,
) -> Response {
    let (encoding, body, etag) = asset.select_representation(request);
    let mut headers: Vec<(Cow<'static, str>, Cow<'static, str>)> = Vec::with_capacity(6);
    headers.push(("Cache-Control".into(), cache_control.into()));
    if asset.compressible {
        headers.push(("Vary".into(), "Accept-Encoding".into()));
    }
    if allow_etag {
        headers.push(("ETag".into(), etag.into()));
        if request
            .header("If-None-Match")
            .is_some_and(|header| if_none_match_matches(header, etag))
        {
            return Response {
                status_code: 304,
                headers,
                data: ResponseBody::empty(),
                upgrade: None,
            };
        }
    }
    headers.push(("Content-Type".into(), asset.content_type.into()));
    if let Some(encoding) = encoding {
        headers.push(("Content-Encoding".into(), encoding.into()));
    }
    Response {
        status_code: 200,
        headers,
        // ponytail: borrow the static asset slice directly so tiny-http sends it via vectored I/O.
        data: ResponseBody::from_static(body),
        upgrade: None,
    }
}

fn asset_index() -> &'static HashMap<&'static str, CachedUiAsset> {
    UI_ASSET_INDEX.get_or_init(|| {
        let mut assets = HashMap::with_capacity(UI_ASSETS.0.len());
        for &(key, raw) in UI_ASSETS.0 {
            assets.insert(key, CachedUiAsset::new(key, raw));
        }
        assets
    })
}

fn is_compressible_mime(content_type: &str) -> bool {
    content_type.starts_with("text/")
        || content_type.contains("javascript")
        || content_type.contains("json")
        || content_type.contains("xml")
        || content_type.contains("svg")
}

fn etag_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(16);
    for &byte in &digest[..8] {
        output.push(char::from(HEX[(byte >> 4) as usize]));
        output.push(char::from(HEX[(byte & 0x0f) as usize]));
    }
    output
}

fn if_none_match_matches(header: &str, etag: &str) -> bool {
    header.split(',').map(str::trim).any(|candidate| {
        candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use std::io::Read;

    fn header_value<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
        response
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_ref())
    }

    fn read_body(response: Response) -> Vec<u8> {
        let (mut reader, _) = response.data.into_reader_and_size();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn immutable_assets_compress_cache_immutably_and_revalidate() {
        let js_key = asset_index()
            .iter()
            .find(|(key, asset)| key.starts_with("_app/immutable/") && asset.compressible)
            .map(|(key, _)| *key)
            .expect("built UI must include a compressible immutable asset");
        let url = format!("/{js_key}");

        let identity = serve(&Request::fake_http("GET", &url, Vec::new(), Vec::new()));
        assert_eq!(identity.status_code, 200);
        assert_eq!(header_value(&identity, "Content-Encoding"), None);
        assert_eq!(
            header_value(&identity, "Cache-Control"),
            Some(IMMUTABLE_CACHE_CONTROL)
        );
        assert_eq!(header_value(&identity, "Vary"), Some("Accept-Encoding"));
        let raw_bytes = read_body(identity);

        let gzip = serve(&Request::fake_http(
            "GET",
            &url,
            vec![("Accept-Encoding".into(), "gzip".into())],
            Vec::new(),
        ));
        assert_eq!(gzip.status_code, 200);
        assert_eq!(header_value(&gzip, "Content-Encoding"), Some("gzip"));
        let gzip_etag = header_value(&gzip, "ETag").unwrap().to_owned();
        let gzip_bytes = read_body(gzip);
        assert!(gzip_bytes.len() < raw_bytes.len());
        let mut decoded = Vec::new();
        GzDecoder::new(gzip_bytes.as_slice())
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, raw_bytes);

        let not_modified = serve(&Request::fake_http(
            "GET",
            &url,
            vec![
                ("Accept-Encoding".into(), "gzip".into()),
                ("If-None-Match".into(), gzip_etag),
            ],
            Vec::new(),
        ));
        assert_eq!(not_modified.status_code, 304);
        assert!(read_body(not_modified).is_empty());

        let brotli = serve(&Request::fake_http(
            "GET",
            &url,
            vec![("Accept-Encoding".into(), "br, gzip".into())],
            Vec::new(),
        ));
        assert_eq!(brotli.status_code, 200);
        assert_eq!(header_value(&brotli, "Content-Encoding"), Some("br"));
        assert!(read_body(brotli).len() < raw_bytes.len());
    }

    #[test]
    fn woff2_fonts_skip_compression_and_missing_app_assets_return_404() {
        if let Some(font_key) = asset_index()
            .keys()
            .find(|key| key.ends_with(".woff2"))
            .copied()
        {
            let response = serve(&Request::fake_http(
                "GET",
                format!("/{font_key}"),
                vec![("Accept-Encoding".into(), "br, gzip".into())],
                Vec::new(),
            ));
            assert_eq!(response.status_code, 200);
            assert_eq!(header_value(&response, "Content-Encoding"), None);
            assert_eq!(header_value(&response, "Vary"), None);
        }

        let missing = serve(&Request::fake_http(
            "GET",
            "/_app/immutable/chunks/does-not-exist.js",
            Vec::new(),
            Vec::new(),
        ));
        assert_eq!(missing.status_code, 404);
    }

    #[test]
    fn share_route_never_emits_etag_or_304() {
        let first = serve(&Request::fake_http("GET", "/share", Vec::new(), Vec::new()));
        assert_eq!(first.status_code, 200);
        assert_eq!(header_value(&first, "ETag"), None);

        let conditional = serve(&Request::fake_http(
            "GET",
            "/share",
            vec![("If-None-Match".into(), "*".into())],
            Vec::new(),
        ));
        assert_eq!(conditional.status_code, 200);
    }

    #[test]
    fn shell_and_version_manifest_disable_caching_and_skip_etag() {
        for url in ["/", "/settings", "/index.html", "/_app/version.json"] {
            let response = serve(&Request::fake_http("GET", url, Vec::new(), Vec::new()));
            assert_eq!(response.status_code, 200, "route {url} must serve 200");
            assert_eq!(
                header_value(&response, "Cache-Control"),
                Some(NO_STORE_CACHE_CONTROL),
                "route {url} must disable caching"
            );
            assert_eq!(header_value(&response, "Pragma"), Some("no-cache"));
            assert_eq!(header_value(&response, "Expires"), Some("0"));
            assert_eq!(header_value(&response, "ETag"), None);

            let conditional = serve(&Request::fake_http(
                "GET",
                url,
                vec![("If-None-Match".into(), "*".into())],
                Vec::new(),
            ));
            assert_eq!(conditional.status_code, 200, "route {url} must not 304");
        }
    }

    #[test]
    fn compressibility_etag_matching_and_reserved_routes_work_under_minimal_ui_stub() {
        static SMALL_JS: [u8; MIN_COMPRESSIBLE_BYTES - 1] = [b'a'; MIN_COMPRESSIBLE_BYTES - 1];
        static THRESHOLD_JS: [u8; MIN_COMPRESSIBLE_BYTES] = [b'a'; MIN_COMPRESSIBLE_BYTES];
        static FONT_BYTES: [u8; 1024] = [0x42; 1024];

        assert!(!CachedUiAsset::new("_app/immutable/small.js", &SMALL_JS).compressible);
        assert!(CachedUiAsset::new("_app/immutable/app.js", &THRESHOLD_JS).compressible);
        assert!(!CachedUiAsset::new("_app/immutable/font.woff2", &FONT_BYTES).compressible);
        assert!(!CachedUiAsset::new("favicon.png", &FONT_BYTES).compressible);
        assert!(is_compressible_mime("image/svg+xml"));

        assert!(if_none_match_matches("\"abc\"", "\"abc\""));
        assert!(if_none_match_matches("W/\"abc\"", "\"abc\""));
        assert!(if_none_match_matches("\"other\", W/\"abc\"", "\"abc\""));
        assert!(if_none_match_matches("*", "\"abc\""));
        assert!(!if_none_match_matches("\"other\"", "\"abc\""));

        static STUB_ENTRIES: &[(&str, &[u8])] = &[
            ("_app/immutable/app.js", &THRESHOLD_JS),
            ("_app/version.json", br#"{"version":"stub"}"#),
            ("index.html", b"<!doctype html>"),
        ];
        let stub = EmbeddedUiAssets(STUB_ENTRIES);
        assert_eq!(
            stub.get_file("index.html").map(|f| f.contents()),
            Some(&b"<!doctype html>"[..])
        );
        assert!(stub.get_file("missing.js").is_none());

        let post = serve(&Request::fake_http("POST", "/", Vec::new(), Vec::new()));
        assert_eq!(post.status_code, 404);
        for reserved in [
            "/api",
            "/api/health",
            "/logs",
            "/logs/snapshot",
            "/recording-coverage",
            "/reporting",
            "/reporting/summary",
        ] {
            let response = serve(&Request::fake_http("GET", reserved, Vec::new(), Vec::new()));
            assert_eq!(response.status_code, 404, "reserved route {reserved}");
        }
    }
}

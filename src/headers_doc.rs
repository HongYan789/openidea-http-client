/// Common HTTP, WebSocket, and Dubbo headers with documentation for completion & hover.
pub const COMMON_HEADERS: &[(&str, &str, &str)] = &[
    ("Accept", "application/json", "Media types acceptable for the response (e.g. `application/json`, `*/*`)."),
    ("Accept-Encoding", "gzip, deflate, br", "Content encodings the client understands."),
    ("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8", "Natural languages preferred by the client."),
    ("Authorization", "Bearer {{token}}", "Credentials to authenticate a user agent with a server (`Basic`, `Bearer`, `Digest`)."),
    ("Cache-Control", "no-cache", "Directives for caching mechanisms in both requests and responses."),
    ("Content-Type", "application/json", "Media type of the request body (`application/json`, `application/x-www-form-urlencoded`, `multipart/form-data`)."),
    ("Cookie", "JSESSIONID={{sessionId}}", "Stored HTTP cookies previously sent by the server with `Set-Cookie`."),
    ("Host", "localhost:8080", "Host and port number of the server to which the request is being sent."),
    ("Origin", "https://example.com", "Origin that caused the request (used in CORS and WebSocket handshakes)."),
    ("Referer", "https://example.com/", "Address of the previous web page from which a link was followed."),
    ("User-Agent", "OpenIDEA-HttpClient/1.0", "Characteristic string identifying the application and OS."),
    ("X-Requested-With", "XMLHttpRequest", "Identifies Ajax requests."),
    ("X-Forwarded-For", "127.0.0.1", "Originating IP address of a client connecting through a proxy."),
    ("If-None-Match", "\"etag\"", "Makes the request conditional on matching ETag."),
    ("If-Modified-Since", "Wed, 21 Oct 2025 07:28:00 GMT", "Makes the request conditional on modification date."),
    // Dubbo specific headers (matching jufeng98/HttpClient)
    ("Interface", "com.example.DemoDubboService", "[Dubbo] Dubbo service interface class name (resolved from project)."),
    ("Interface-Name", "com.example.DemoDubboService", "[Dubbo] Fully qualified Dubbo service interface name."),
    ("Method", "getInfo", "[Dubbo] Dubbo RPC method name to invoke."),
    ("Version", "1.0.0", "[Dubbo] Dubbo service version."),
    ("Group", "default", "[Dubbo] Dubbo service group."),
    ("Registry", "zookeeper://127.0.0.1:2181", "[Dubbo] Registry center URL (ZooKeeper / Nacos). Overrides direct URL host/port."),
    ("Arg0-Type", "com.example.dto.ReqDto", "[Dubbo] Fully qualified Java type name of argument 0 (when interface is not in project)."),
    ("Arg1-Type", "java.lang.String", "[Dubbo] Fully qualified Java type name of argument 1."),
];

pub fn header_doc(name: &str) -> Option<&'static str> {
    COMMON_HEADERS
        .iter()
        .find(|(k, _, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, _, doc)| *doc)
}

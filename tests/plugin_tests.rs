use openidea_http_client::cookies::CookieJar;
use openidea_http_client::curl::{curl_to_http, request_to_curl};
use openidea_http_client::env::LoadedEnvironments;
use openidea_http_client::js_engine::{JsRuntimeContext, eval_json_path, eval_simple_xpath, execute_js};
use openidea_http_client::model::{ProjectApiIndex, RequestKind};
use openidea_http_client::parser::parse_http_document;
use openidea_http_client::spring_scanner::{generate_http_for_endpoint, match_endpoint, scan_source_file};
use openidea_http_client::variables::VariableContext;
use openidea_http_client::HttpClientPlugin;
use openidea_plugin::hover::HoverProvider;
use openidea_plugin::language_features::LanguageFeatures;
use openidea_plugin::mock::MockHost;
use openidea_plugin::providers::{Document, Providers};
use openidea_plugin::search::SearchProvider;
use openidea_plugin::{HttpResponse, Plugin, Position};

#[test]
fn parses_http_ws_dubbo_mock_and_scripts() {
    let text = r#"
import auth.http

<! {%
    client.global.set('gKey', 'gVal');
%}

@host = https://api.example.com

### Get User
# @no-cookie-jar
< {%
    request.variables.set('sig', 'abc');
%}
GET {{host}}/users?
    page=1&
    size=20
Accept: application/json

> {%
    client.test("ok", () => {
        client.assert(response.status === 200, "expected 200");
    });
%}
>> ./out/user.json

### WS Stream
WEBSOCKET wss://api.example.com/ws

### Dubbo Call
DUBBO dubbo://127.0.0.1:20880
Interface-Name: com.example.OrderDubboService
Method: getOrder
Version: 1.0.0

{
  "orderId": 123
}

### Mock Server
# @responseStatus 201
MOCK_SERVER http://localhost:8088
Content-Type: application/json

{"ok": true}
"#;

    let doc = parse_http_document(text);
    assert_eq!(doc.imports.len(), 1);
    assert_eq!(doc.imports[0].path, "auth.http");
    assert_eq!(doc.global_scripts.len(), 1);
    assert_eq!(doc.variables.len(), 1);
    assert_eq!(doc.variables[0].name, "host");
    assert_eq!(doc.requests.len(), 4);

    let r0 = &doc.requests[0];
    assert_eq!(r0.kind, RequestKind::Http);
    assert_eq!(r0.method, "GET");
    assert_eq!(r0.url, "{{host}}/users?page=1&size=20");
    assert!(r0.has_directive("no-cookie-jar"));
    assert_eq!(r0.pre_scripts.len(), 1);
    assert_eq!(r0.post_scripts.len(), 1);
    assert_eq!(r0.response_redirect.as_ref().unwrap().path, "./out/user.json");

    assert_eq!(doc.requests[1].kind, RequestKind::WebSocket);
    assert_eq!(doc.requests[2].kind, RequestKind::Dubbo);
    assert_eq!(doc.requests[3].kind, RequestKind::MockServer);
    assert_eq!(doc.requests[3].directive_value("responseStatus"), Some("201"));
}

#[test]
fn resolves_variables_env_and_builtins() {
    let envs = LoadedEnvironments::parse(
        Some("/proj/http-client.env.json".into()),
        Some(r#"{"$shared":{"common":"1"},"dev":{"host":"http://localhost:8080","token":"pub"}}"#.into()),
        Some("/proj/http-client.private.env.json".into()),
        Some(r#"{"dev":{"token":"secret-priv"}}"#.into()),
    );
    let (shared, pub_e, priv_e) = envs.vars_for_env(Some("dev"));
    let mut ctx = VariableContext::new("/proj".into(), "/proj/.idea/httpRequests".into());
    ctx.shared_env = shared;
    ctx.public_env = pub_e;
    ctx.private_env = priv_e;
    ctx.file_vars.insert("ver".into(), "v1".into());

    let no_files = |_: &str| None;
    let out = ctx.substitute("{{host}}/{{ver}}?t={{token}}&c={{common}}&id={{$uuid}}", &no_files);
    assert!(out.starts_with("http://localhost:8080/v1?t=secret-priv&c=1&id="));
    assert!(!out.contains("{{$uuid}}"));

    let b64 = ctx.substitute("{{$fileToBase64('a.txt')}}", &|p| {
        if p == "a.txt" { Some(b"hello".to_vec()) } else { None }
    });
    assert_eq!(b64, "aGVsbG8=");

    let def = envs.find_variable_definition("token", Some("dev"));
    assert_eq!(def.unwrap().0, "/proj/http-client.private.env.json");
}

#[test]
fn cookie_jar_stores_and_matches_cookies() {
    let mut jar = CookieJar::default();
    jar.store_set_cookie(
        "https://api.example.com/v1/login",
        "SESSION=xyz123; Path=/v1; HttpOnly; Secure",
        1000,
    );
    assert_eq!(
        jar.cookie_header_for("https://api.example.com/v1/profile", 1010),
        Some("SESSION=xyz123".to_string())
    );
    // Secure cookie must not be sent over plain HTTP
    assert_eq!(
        jar.cookie_header_for("http://api.example.com/v1/profile", 1010),
        None
    );
    // Path mismatch
    assert_eq!(
        jar.cookie_header_for("https://api.example.com/v2/profile", 1010),
        None
    );
}

#[test]
fn js_engine_executes_crypto_tests_and_jsonpath() {
    let mut ctx = JsRuntimeContext {
        request_body: r#"{"prop":"value"}"#.to_string(),
        response_status: 200,
        response_content_type: "application/json; charset=utf-8".to_string(),
        response_body_raw: r#"{"errno":0,"data":{"token":"tok-999"}}"#.to_string(),
        response_body_json: Some(serde_json::json!({"errno": 0, "data": {"token": "tok-999"}})),
        ..Default::default()
    };

    execute_js(
        r#"
        const hash = crypto.sha256().updateWithText(request.body.tryGetSubstituted()).digest().toHex();
        request.variables.set("hash", hash);
        const sig = crypto.hmac.sha256().withTextSecret("secret").updateWithText("hello").digest().toHex();
        request.variables.set("sig", sig);
        client.global.set("tok", response.body.data.token);
        client.test("Status is 200", () => {
            client.assert(response.status === 200, "not 200");
            client.assert(response.contentType.mimeType === "application/json", "not json");
        });
        const errno = jsonPath(response.body, "$.errno");
        console.log("errno:", errno);
        "#,
        &mut ctx,
    );

    assert_eq!(ctx.request_vars.get("hash").unwrap().len(), 64);
    assert_eq!(ctx.request_vars.get("sig").unwrap().len(), 64);
    assert_eq!(ctx.global_vars.get("tok").map(String::as_str), Some("tok-999"));
    assert_eq!(ctx.tests.len(), 1);
    assert!(ctx.tests[0].passed);
    assert_eq!(ctx.logs, vec!["errno: 0"]);

    assert_eq!(
        eval_json_path(&serde_json::json!({"a":{"b":[10,20]}}), "$.a.b[1]"),
        serde_json::json!(20)
    );
    assert_eq!(
        eval_simple_xpath("<slideshow><slide><title>Wake up</title></slide></slideshow>", "/slideshow/slide/title"),
        "Wake up"
    );
}

#[test]
fn curl_round_trip_conversion() {
    let http = curl_to_http(
        r#"curl -X POST 'https://api.example.com/items' -H 'Content-Type: application/json' -d '{"a":1}'"#,
    )
    .unwrap();
    assert!(http.contains("POST https://api.example.com/items"));
    assert!(http.contains("Content-Type: application/json"));
    assert!(http.contains(r#"{"a":1}"#));

    let doc = parse_http_document(&http);
    let req = &doc.requests[0];
    let hdrs: Vec<_> = req.headers.iter().map(|h| (h.name.clone(), h.value.clone())).collect();
    let curl = request_to_curl(req, &req.url, &hdrs, req.body.as_deref());
    assert!(curl.contains("-X POST"));
    assert!(curl.contains("https://api.example.com/items"));
}

#[test]
fn spring_scanner_indexes_controllers_and_beans_for_navigation() {
    let mut index = ProjectApiIndex::default();
    let controller = r#"
package com.example.web;

@RestController
@RequestMapping("/api/orders")
public class OrderController {
    /** Create a new order */
    @PostMapping("/create")
    public OrderResp createOrder(@RequestBody CreateOrderReq req) {
        return null;
    }
}
"#;
    let dto = r#"
package com.example.web;

public class CreateOrderReq {
    /** Customer order number */
    private String orderNo;
    private Long amount;
}
"#;
    scan_source_file("/proj/OrderController.java", controller, &mut index);
    scan_source_file("/proj/CreateOrderReq.java", dto, &mut index);

    assert_eq!(index.endpoints.len(), 1);
    let ep = match_endpoint(&index, "POST", "http://localhost:8080/api/orders/create").unwrap();
    assert_eq!(ep.method_name, "createOrder");
    assert_eq!(ep.request_body_type.as_deref(), Some("CreateOrderReq"));

    let generated = generate_http_for_endpoint(ep, &index);
    assert!(generated.contains("POST http://localhost:8080/api/orders/create"));
    assert!(generated.contains("\"orderNo\": \"\""));

    // Verify plugin providers: definition, hover, completion, gutter actions
    let mut plugin = HttpClientPlugin::default();
    plugin.api_index = index;
    let http_doc = Document {
        path: "/proj/test.http".into(),
        language: "http".into(),
        version: 1,
        text: "POST http://localhost:8080/api/orders/create\nContent-Type: application/json\n\n{\n  \"orderNo\": \"123\"\n}\n".into(),
    };
    // URL -> Controller method definition
    let defs = plugin.definition(&http_doc, Position::new(0, 12));
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].path, "/proj/OrderController.java");

    // JSON key -> DTO field definition & hover
    let field_defs = plugin.definition(&http_doc, Position::new(4, 5));
    assert_eq!(field_defs.len(), 1);
    assert_eq!(field_defs[0].path, "/proj/CreateOrderReq.java");

    let field_hover = plugin.hover(&http_doc, Position::new(4, 5)).unwrap();
    assert!(field_hover.markdown.contains("CreateOrderReq.orderNo"));
    assert!(field_hover.markdown.contains("Customer order number"));

    // Plain HTTP request emits our distinct custom blue HTTP gutter icon
    let plain_gutters = plugin.gutter_actions(&http_doc);
    assert_eq!(plain_gutters.len(), 1);
    assert_eq!(plain_gutters[0].icon.as_deref(), Some("icons/run-http.svg"));

    // Mixed DUBBO + HTTP file emits distinct icons for DUBBO and HTTP
    let mixed_doc = Document {
        path: "/proj/mixed.http".into(),
        language: "http".into(),
        version: 1,
        text: "### pdf\nDUBBO dubbo://127.0.0.1:20880\nInterface-Name: com.example.Demo\nMethod: run\n\n### http\nGET https://example.com/api\n".into(),
    };
    let mixed_gutters = plugin.gutter_actions(&mixed_doc);
    assert_eq!(mixed_gutters.len(), 2);
    assert_eq!(mixed_gutters[0].icon.as_deref(), Some("icons/run-dubbo.svg"));
    assert_eq!(mixed_gutters[1].icon.as_deref(), Some("icons/run-http.svg"));
}

#[test]
fn mock_host_executes_http_request_and_search_everywhere() {
    let mock = MockHost::install().with_capabilities(&[
        "project.read",
        "editor.read",
        "storage",
        "net:example.com",
    ]);
    mock.open_editor(
        "/project/demo.http",
        "http",
        "### Ping\nGET https://example.com/ping\nAccept: application/json\n\n> {%\n  client.global.set('seen', response.body.msg);\n%}\n",
        &[(1, 0, 1, 0)],
    );
    mock.on_fetch(|req| {
        assert_eq!(req.method, "GET");
        assert_eq!(req.url, "https://example.com/ping");
        Ok(HttpResponse {
            status: 200,
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("Set-Cookie".into(), "sid=abc; Path=/".into()),
            ],
            body: br#"{"msg":"pong"}"#.to_vec(),
        })
    });

    let mut plugin = HttpClientPlugin::default();
    let inv = mock.invocation();
    plugin.run_command("run-request", &inv, Some("0")).unwrap();

    let resp = plugin.latest_response.as_ref().unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(plugin.global_vars.get("seen").map(String::as_str), Some("pong"));
    assert_eq!(plugin.cookie_jar.entries.len(), 1);
    assert_eq!(plugin.cookie_jar.entries[0].name, "sid");

    // Search Everywhere custom category
    let page = plugin.search("spring-apis", "", 10, &inv).unwrap();
    assert_eq!(page.items.len(), 0);
}

#[test]
fn dynamic_env_switching_changes_actual_request_url_and_rerun() {
    use openidea_plugin::views::{ViewEvent, Views};
    use std::cell::RefCell;
    use std::rc::Rc;

    let mock = MockHost::install().with_capabilities(&[
        "project.read",
        "editor.read",
        "storage",
        "net:zlpt-fat.jztweb.com",
        "net:zlpt-pre.jztweb.com",
        "net:zlpt-dev.jztweb.com",
    ]);
    mock.add_file(
        "http-client.env.json",
        r#"{
            "fat": { "CAAUTH_WEB_HOST": "https://zlpt-fat.jztweb.com", "TOKEN": "tok-fat" },
            "pre": { "CAAUTH_WEB_HOST": "https://zlpt-pre.jztweb.com", "TOKEN": "tok-pre" },
            "dev": { "CAAUTH_WEB_HOST": "https://zlpt-dev.jztweb.com", "TOKEN": "tok-dev" }
        }"#,
    );
    mock.open_editor(
        "/project/ocr.http",
        "http",
        "### OCR\nPOST {{CAAUTH_WEB_HOST}}/api/ocr\nzhcaitoken: {{TOKEN}}\n\n{}\n",
        &[(1, 0, 1, 0)],
    );

    let seen_urls: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_clone = Rc::clone(&seen_urls);
    mock.on_fetch(move |req| {
        let tok = req
            .headers
            .iter()
            .find(|(k, _)| k == "zhcaitoken")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        seen_clone.borrow_mut().push((req.url.clone(), tok));
        Ok(HttpResponse {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: br#"{"code":200}"#.to_vec(),
        })
    });

    let mut plugin = HttpClientPlugin::default();
    let inv = mock.invocation();

    // 1. Switch to fat and run
    plugin.run_command("switch-env", &inv, Some("fat")).unwrap();
    assert_eq!(plugin.active_env.as_deref(), Some("fat"));
    plugin.run_command("run-request", &inv, Some("0")).unwrap();
    let first_id = plugin.latest_response.as_ref().unwrap().id.clone();

    // 2. Switch to pre via WebView popover message, clear in-memory executed_specs (simulate reload),
    //    and rerun the selected history item -> MUST hit zlpt-pre with tok-pre!
    plugin
        .handle("http-client", ViewEvent::Message(r#"{"op":"switch-env","env":"pre"}"#.into()), &inv)
        .unwrap();
    assert_eq!(plugin.active_env.as_deref(), Some("pre"));
    plugin.executed_specs.clear();
    plugin
        .handle(
            "http-client",
            ViewEvent::Message(format!(r#"{{"op":"rerun-latest","id":"{first_id}"}}"#)),
            &inv,
        )
        .unwrap();

    // 3. Switch to dev via command -> MUST sync active_env AND hit zlpt-dev!
    plugin.run_command("switch-env", &inv, Some("dev")).unwrap();
    assert_eq!(plugin.active_env.as_deref(), Some("dev"));
    #[cfg(feature = "native-env-sync")]
    assert_eq!(
        openidea_plugin::host::http_environment(Some("/project/ocr.http")).as_deref(),
        Some("dev")
    );
    plugin.run_command("run-request", &inv, Some("0")).unwrap();

    // 4. Native OpenIDEA `.http` toolbar fires `http-environment-changed` -> MUST sync plugin to `fat`!
    plugin.handle_events(
        &[openidea_plugin::Event::Other {
            kind: "http-environment-changed".into(),
            data: r#"{"path":"/project/ocr.http","environment":"fat"}"#.into(),
        }],
        &inv,
    );
    assert_eq!(plugin.active_env.as_deref(), Some("fat"));

    let calls = seen_urls.borrow();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0], ("https://zlpt-fat.jztweb.com/api/ocr".into(), "tok-fat".into()));
    assert_eq!(calls[1], ("https://zlpt-pre.jztweb.com/api/ocr".into(), "tok-pre".into()));
    assert_eq!(calls[2], ("https://zlpt-dev.jztweb.com/api/ocr".into(), "tok-dev".into()));
}

#[test]
fn http_after_dubbo_surfaces_unresolved_var_error_in_history_and_succeeds_in_matching_env() {
    let mock = MockHost::install().with_capabilities(&[
        "project.read",
        "editor.read",
        "storage",
        "net:user-fileconvert-int.fat.yyjzt.com",
    ]);
    let http_content = r#"### pdf转图片
DUBBO {{USER_FILE_CONVER_DUBBO_HOST}}
Content-Type: application/json
Interface-Name: com.jzt.zhcai.user.front.externalApi.file.api.FileConverDubboApi
Method: pdfToImageUrl
Arg0-Type: java.lang.String

{
  "Arg0-Type":"https://example.com/a.pdf"
}

### pdf转图片-http
GET {{USER_FILE_CONVERT_HOST}}/api/convert/pdf2Image?fileUrl=https://example.com/a.pdf
Content-Type: application/json
"#;
    let env_json = r#"{
  "local": {
    "USER_FILE_CONVERT_HOST": "https://user-fileconvert-int.fat.yyjzt.com/fileconvert",
    "USER_FILE_CONVER_DUBBO_HOST": "dubbo://10.19.149.57:16002"
  },
  "dev": {
    "USER_FILE_CONVER_DUBBO_HOST": "dubbo://10.4.9.61:16036"
  }
}"#;
    mock.add_file("http-client.env.json", env_json);
    mock.open_editor("/project/dubbo-convert.http", "http", http_content, &[(1, 0, 1, 0)]);
    mock.on_fetch(|req| {
        Ok(HttpResponse {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: format!(r#"{{"url":"{}"}}"#, req.url).into_bytes(),
        })
    });

    let mut plugin = HttpClientPlugin::default();
    let inv = mock.invocation();

    // In `dev`, USER_FILE_CONVERT_HOST is undefined -> must record visible error in history (not silently fail)
    plugin.run_command("switch-env", &inv, Some("dev")).unwrap();
    plugin.run_command("run-request", &inv, Some("1")).unwrap();
    let err_rec = plugin
        .latest_response
        .as_ref()
        .expect("error record should be recorded");
    assert!(
        err_rec
            .error
            .as_deref()
            .unwrap_or("")
            .contains("USER_FILE_CONVERT_HOST")
    );
    assert_eq!(err_rec.status, 0);

    // Switch to `local` where USER_FILE_CONVERT_HOST IS defined -> must succeed with 200
    plugin
        .run_command("switch-env", &inv, Some("local"))
        .unwrap();
    plugin.run_command("run-request", &inv, Some("1")).unwrap();
    let ok_rec = plugin.latest_response.as_ref().expect("ok record");
    assert_eq!(ok_rec.status, 200);
    assert!(ok_rec
        .url
        .starts_with("https://user-fileconvert-int.fat.yyjzt.com/fileconvert/api/convert/pdf2Image"));
}

#[test]
fn resolves_java_dubbo_interface_method_overloads_and_param_order() {
    let mock = MockHost::install().with_capabilities(&["project.read"]);
    let java_src = r#"package com.jzt.zhcai.user.companyinfo;

import java.util.List;
import com.jzt.zhcai.user.companyinfo.dto.CompanyQueryReq;

public interface CompanyInfoDubboApi {
    List<Long> getTenantIdsByDzsyWaitCheck();

    List<Object> getCompanyInfoByCompanyNames(List<String> companyNameList, Long storeId);

    List<Object> getCompanyInfoByCompanyIds(List<Long> companyIds);

    List<Object> getCompanyInfoByCompanyIds(List<Long> companyIdList, Long storeId);

    Object getCompanyStoreBaseInfoAndLastQualification(CompanyQueryReq request);
}
"#;
    mock.add_file(
        "src/main/java/com/jzt/zhcai/user/companyinfo/CompanyInfoDubboApi.java",
        java_src,
    );
    let inv = mock.invocation();
    let project = inv.project().expect("mock project");

    // 1. Empty args `{}`
    let res = openidea_http_client::executor::resolve_java_dubbo_method_params(
        &project,
        "com.jzt.zhcai.user.companyinfo.CompanyInfoDubboApi",
        "getTenantIdsByDzsyWaitCheck",
        &[],
    )
    .expect("0-arg method should resolve");
    assert_eq!(res.0, Vec::<String>::new());
    assert_eq!(res.1, Vec::<String>::new());

    // 2. Multi-arg with reversed JSON key order -> must return declaration order
    let res = openidea_http_client::executor::resolve_java_dubbo_method_params(
        &project,
        "com.jzt.zhcai.user.companyinfo.CompanyInfoDubboApi",
        "getCompanyInfoByCompanyNames",
        &["storeId".to_string(), "companyNameList".to_string()],
    )
    .expect("multi-arg method should resolve");
    assert_eq!(res.0, vec!["companyNameList", "storeId"]);
    assert_eq!(res.1, vec!["java.util.List", "java.lang.Long"]);

    // 3. Overloaded method: 1-arg variant
    let res = openidea_http_client::executor::resolve_java_dubbo_method_params(
        &project,
        "com.jzt.zhcai.user.companyinfo.CompanyInfoDubboApi",
        "getCompanyInfoByCompanyIds",
        &["companyIds".to_string()],
    )
    .expect("1-arg overload should resolve");
    assert_eq!(res.0, vec!["companyIds"]);
    assert_eq!(res.1, vec!["java.util.List"]);

    // 4. Overloaded method: 2-arg variant
    let res = openidea_http_client::executor::resolve_java_dubbo_method_params(
        &project,
        "com.jzt.zhcai.user.companyinfo.CompanyInfoDubboApi",
        "getCompanyInfoByCompanyIds",
        &["companyIdList".to_string(), "storeId".to_string()],
    )
    .expect("2-arg overload should resolve");
    assert_eq!(res.0, vec!["companyIdList", "storeId"]);
    assert_eq!(res.1, vec!["java.util.List", "java.lang.Long"]);

    // 5. POJO DTO argument
    let res = openidea_http_client::executor::resolve_java_dubbo_method_params(
        &project,
        "com.jzt.zhcai.user.companyinfo.CompanyInfoDubboApi",
        "getCompanyStoreBaseInfoAndLastQualification",
        &["request".to_string()],
    )
    .expect("POJO arg method should resolve");
    assert_eq!(res.0, vec!["request"]);
    assert_eq!(
        res.1,
        vec!["com.jzt.zhcai.user.companyinfo.dto.CompanyQueryReq"]
    );
}

#[test]
fn strips_trailing_slash_comments_between_dubbo_requests() {
    let text = r#"// Interface-Name版
### 入参为对象-Interface-Name版
DUBBO dubbo://10.4.9.61:16036
Content-Type: application/json
Interface-Name: com.jzt.zhcai.user.front.externalApi.file.api.FileConverDubboApi
Method: addCenterWatermark
Arg0-Type: com.jzt.zhcai.user.front.externalApi.file.dto.WatermarkDTO

{
  "Arg0-Type": {
    "fileUrl": "https://example.com/a.pdf"
  }
}



// Interface版
### 入参为空-Interface版
DUBBO dubbo://10.4.9.61:16002
Interface: com.jzt.zhcai.user.companyinfo.CompanyInfoDubboApi
Method: getTenantIdsByDzsyWaitCheck

{
}
"#;
    let doc = parse_http_document(text);
    assert_eq!(doc.requests.len(), 2);
    let body0 = doc.requests[0].body.as_deref().unwrap();
    assert!(!body0.contains("// Interface版"), "trailing // comment leaked into body: {body0}");
    let parsed: serde_json::Value = serde_json::from_str(body0).expect("body0 must be valid JSON");
    assert_eq!(
        parsed["Arg0-Type"]["fileUrl"].as_str(),
        Some("https://example.com/a.pdf")
    );
}

#[test]
fn copy_as_curl_substitutes_active_env_and_file_variables() {
    let mock = MockHost::install().with_capabilities(&[
        "project.read",
        "editor.read",
        "storage",
        "clipboard",
    ]);
    mock.add_file(
        "http-client.env.json",
        r#"{"dev":{"HOST":"https://api.dev.example.com","CLIENT":"SYS"}}"#,
    );
    mock.add_file(
        "http-client.private.env.json",
        r#"{"dev":{"TOKEN":"secret-123"}}"#,
    );
    let http = r#"@path = /v1/users
### Query
POST {{HOST}}{{path}}
Content-Type: application/json
X-Client: {{CLIENT}}
Authorization: Bearer {{TOKEN}}

{"client":"{{CLIENT}}"}
"#;
    mock.open_editor("/project/test.http", "http", http, &[(2, 0, 2, 0)]);
    let mut plugin = HttpClientPlugin::default();
    let inv = mock.invocation();
    plugin.run_command("switch-env", &inv, Some("dev")).unwrap();
    let curl = plugin
        .run_command("copy-as-curl", &inv, None)
        .unwrap()
        .expect("curl command");
    assert!(curl.contains("https://api.dev.example.com/v1/users"), "got: {curl}");
    assert!(curl.contains("X-Client: SYS"), "got: {curl}");
    assert!(curl.contains("Authorization: Bearer secret-123"), "got: {curl}");
    assert!(curl.contains(r#"{"client":"SYS"}"#), "got: {curl}");
    assert!(!curl.contains("{{"), "unresolved variable remained: {curl}");
}

#[test]
fn multipart_file_upload_preserves_exact_binary_header_without_extra_blank_lines() {
    let mock = MockHost::install().with_capabilities(&[
        "project.read",
        "editor.read",
        "storage",
        "net:127.0.0.1",
        "net.http:127.0.0.1",
    ]);
    let fake_xlsx: Vec<u8> = vec![0x50, 0x4B, 0x03, 0x04, 0x14, 0x00, 0x06, 0x00, 0xDE, 0xAD];
    mock.add_file_bytes("uploads/template.xlsx", &fake_xlsx);
    let http = r#"### 九州众采-批量维护业务经理（Excel导入）
POST http://127.0.0.1:8080/user/api/platform/usercompanyinfo/batchImportBusinessManager
Content-Type: multipart/form-data; boundary=WebAppBoundary 


--WebAppBoundary
Content-Disposition: form-data; name="file"; filename="template.xlsx"
Content-Type: application/octet-stream


< ./uploads/template.xlsx
--WebAppBoundary--
"#;
    mock.open_editor("/project/upload.http", "http", http, &[(1, 0, 1, 0)]);

    let captured_body = std::rc::Rc::new(std::cell::RefCell::new(Vec::<u8>::new()));
    let cap_clone = std::rc::Rc::clone(&captured_body);
    mock.on_fetch(move |req| {
        if let Some(b) = &req.body {
            *cap_clone.borrow_mut() = b.clone();
        }
        Ok(HttpResponse {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: br#"{"success":true}"#.to_vec(),
        })
    });

    let mut plugin = HttpClientPlugin::default();
    let inv = mock.invocation();
    plugin.run_command("run-request", &inv, Some("0")).unwrap();

    let wire = captured_body.borrow();
    let expected_prefix = b"--WebAppBoundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"template.xlsx\"\r\nContent-Type: application/octet-stream\r\n\r\n";
    assert!(
        wire.starts_with(expected_prefix),
        "multipart headers should end with a single CRLF CRLF before binary bytes, got: {:?}",
        String::from_utf8_lossy(&wire[..wire.len().min(180)])
    );
    let after_headers = &wire[expected_prefix.len()..];
    assert!(
        after_headers.starts_with(&fake_xlsx),
        "binary xlsx magic bytes PK\\x03\\x04 must appear immediately after single blank line (no extra leading CRLF), got: {:?}",
        &after_headers[..after_headers.len().min(16)]
    );
    assert!(
        after_headers[fake_xlsx.len()..].starts_with(b"\r\n--WebAppBoundary--\r\n"),
        "closing boundary must follow binary bytes cleanly"
    );

    let rec = plugin.latest_response.as_ref().expect("response recorded");
    assert_eq!(rec.status, 200);
    assert!(
        rec.request_body
            .as_deref()
            .unwrap_or("")
            .contains("(10 bytes)"),
        "request preview should summarize binary file size cleanly"
    );
}

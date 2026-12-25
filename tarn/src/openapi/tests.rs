use super::*;
use serde_json::json;
use std::collections::HashMap;
use tempfile::TempDir;

const V30: &str = r##"
openapi: 3.0.3
servers:
  - url: https://api.example.com/v1
paths:
  /users:
    get:
      operationId: listUsers
      responses:
        200:
          description: ok
          headers:
            X-Total: { required: true, schema: { type: integer } }
            X-Page: { schema: { type: integer } }
          content:
            application/json:
              schema: { type: array, items: { $ref: "#/components/schemas/User" } }
    post:
      responses:
        "201": { $ref: "#/components/responses/One" }
        4XX:
          description: refused
          content:
            application/problem+json: { schema: { type: object, required: [title] } }
            text/*: {}
  /users/{id}:
    get:
      operationId: getUser
      responses:
        "200": { $ref: "#/components/responses/One" }
        default: { description: any }
  /users/me:
    get:
      operationId: me
      responses: { "200": { description: ok } }
  /files/{name}.json:
    get: { responses: {} }
  /files/{name}:
    delete: { responses: { "204": { description: gone } } }
components:
  responses:
    One:
      description: a user
      content:
        application/json: { schema: { $ref: "#/components/schemas/User" } }
  schemas:
    User:
      type: object
      required: [id, password]
      additionalProperties: false
      properties:
        id: { type: string, format: uuid }
        password: { type: string, writeOnly: true }
        nick: { type: string, nullable: true, enum: [a, b] }
        boss: { nullable: true, allOf: [{ $ref: "#/components/schemas/User" }] }
"##;

fn read(text: &str) -> Result<Spec, String> {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("openapi.yaml");
    std::fs::write(&path, text).unwrap();
    Spec::read(&path)
}

fn spec() -> Spec {
    read(V30).unwrap()
}

fn respond(status: u16, content_type: Option<&str>, body: &str) -> HttpResponse {
    let mut headers = HashMap::from([("x-total".to_string(), "1".to_string())]);
    if let Some(content_type) = content_type {
        headers.insert("content-type".into(), content_type.into());
    }
    HttpResponse {
        status,
        headers,
        body_bytes: body.as_bytes().to_vec(),
        method: "GET".into(),
        ..crate::assert::tests::mock_response(status)
    }
}

fn found(spec: &Spec, method: &str, url: &str) -> String {
    match spec.find(method, url) {
        Found::Operation(index) => spec.operations()[index].path.clone(),
        Found::OtherMethods(methods) => methods.join("|"),
        Found::Nothing => "nothing".into(),
    }
}

/// Check `body` as the 200 JSON answer of an operation with `schema`.
fn check_schema(version: &str, schema: Value, body: Value) -> Result<String, String> {
    let document = json!({
        "openapi": version,
        "paths": { "/x": { "get": { "responses": { "200": {
            "content": { "application/json": { "schema": schema } }
        }}}}},
        "components": { "schemas": {
            "Node": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string" },
                    "next": { "$ref": "#/components/schemas/Node" }
                }
            }
        }}
    });
    let body = body.to_string();
    read(&document.to_string())
        .unwrap()
        .check(0, &respond(200, Some("application/json"), &body))
}

#[test]
fn a_url_is_matched_with_and_without_the_base_path_of_the_server() {
    let spec = spec();
    for (method, url, expected) in [
        ("GET", "https://api.example.com/v1/users", "/users"),
        ("get", "http://localhost:3000/users?page=2#top", "/users"),
        ("GET", "http://localhost/users/", "/users"),
        ("GET", "http://localhost/v1/users/7", "/users/{id}"),
        ("GET", "http://localhost/users/me", "/users/me"),
        ("GET", "http://localhost/users/m%65", "/users/me"),
        ("GET", "http://localhost/files/a.json", "/files/{name}.json"),
        ("DELETE", "http://localhost/files/a.json", "/files/{name}"),
        ("GET", "http://localhost/files/a", "DELETE"),
        ("PATCH", "http://localhost/users", "GET|POST"),
        ("GET", "http://localhost/v2/users", "nothing"),
        ("GET", "http://localhost/users/7/roles", "nothing"),
        ("GET", "http://localhost", "nothing"),
    ] {
        assert_eq!(found(&spec, method, url), expected, "{method} {url}");
    }
}

#[test]
fn servers_of_a_path_and_variables_give_its_base() {
    let spec = read(
        r#"
openapi: 3.1
servers:
  - url: "{root}/{version}"
    variables:
      root: { default: "https://x.test/api" }
      version: { default: v1 }
paths:
  /a: { get: { responses: {} } }
  /b:
    servers: [{ url: /other }]
    get: { responses: {} }
  /: { get: { responses: {} } }
"#,
    )
    .unwrap();
    for (url, expected) in [
        ("http://localhost/api/v1/a", "/a"),
        ("http://localhost/api/v2/a", "/a"),
        ("http://localhost/other/b", "/b"),
        ("http://localhost/b", "/b"),
        ("http://localhost/api/v1/b", "nothing"),
        ("http://localhost/api/v1", "/"),
        ("http://localhost", "/"),
    ] {
        assert_eq!(found(&spec, "GET", url), expected, "{url}");
    }
}

#[test]
fn a_response_is_looked_up_by_code_then_class_then_default() {
    let spec = spec();
    let operation = &spec.operations()[spec.by_id("getUser").unwrap()];
    assert_eq!(operation.response_for(200), Some(0));
    assert_eq!(operation.response_for(503), Some(1));
    let create = spec
        .operations()
        .iter()
        .find(|o| o.name() == "POST /users")
        .unwrap();
    let statuses: Vec<&str> = create.statuses().collect();
    assert_eq!(statuses, ["201", "4XX"]);
    assert_eq!(create.response_for(422), Some(1));
    assert_eq!(create.response_for(500), None);
}

#[test]
fn what_the_document_says_passes() {
    let spec = spec();
    let id = "9f1b6c1e-7a57-4c2e-9d3e-0b8f0a4c1d2e";
    let user = json!({ "id": id, "nick": null, "boss": { "id": id, "boss": null } });
    let users = json!([user]).to_string();
    let list = spec.by_id("listUsers").unwrap();
    assert_eq!(
        spec.check(
            list,
            &respond(200, Some("application/json; charset=utf-8"), &users)
        ),
        Ok("200 application/json; charset=utf-8".into())
    );
    // Nothing is documented about the body of these.
    let get = spec.by_id("getUser").unwrap();
    assert_eq!(
        spec.check(get, &respond(500, Some("text/html"), "<p>")),
        Ok("500".into())
    );
    let file = Found::Operation(0);
    assert_ne!(file, spec.find("GET", "http://x/files/a.json"));
    let Found::Operation(file) = spec.find("GET", "http://x/files/a.json") else {
        panic!("not found")
    };
    assert_eq!(
        spec.check(file, &respond(418, None, "")),
        Ok("418, no responses are documented".into())
    );
}

#[test]
fn what_the_document_does_not_say_fails() {
    let spec = spec();
    let list = spec.by_id("listUsers").unwrap();
    let Found::Operation(create) = spec.find("POST", "http://x/users") else {
        panic!("not found")
    };
    let json = Some("application/json");
    for (operation, response, expected) in [
        (
            list,
            respond(404, json, "{}"),
            "status 404 is not documented, only 200",
        ),
        (
            create,
            respond(500, json, "{}"),
            "status 500 is not documented, only 201, 4XX",
        ),
        (
            list,
            respond(200, Some("text/html"), "<p>"),
            "the 200 response is text/html; documented is application/json",
        ),
        (
            list,
            respond(200, None, "[]"),
            "the 200 response has no Content-Type; documented is application/json",
        ),
        (
            list,
            respond(200, json, ""),
            "the 200 response has no body; documented is application/json",
        ),
        (
            list,
            respond(200, json, "[{"),
            "the body of the 200 response is not JSON: ",
        ),
        (
            list,
            respond(200, json, r#"[{"id":"7","nick":"c","extra":1}]"#),
            "the body of the 200 response does not match its schema: ",
        ),
        (
            create,
            respond(400, Some("application/problem+json"), "{}"),
            "the body of the 400 response does not match its schema: (root): \"title\" is a required property",
        ),
    ] {
        let problem = spec.check(operation, &response).unwrap_err();
        assert!(problem.starts_with(expected), "{problem}");
    }
    let mut without_header = respond(200, json, "[]");
    without_header.headers.remove("x-total");
    assert_eq!(
        spec.check(list, &without_header),
        Err("the 200 response has no required header X-Total".into())
    );
}

#[test]
fn a_schema_failure_names_each_place() {
    let spec = spec();
    let list = spec.by_id("listUsers").unwrap();
    let body = r#"[{"id":"7","nick":"c","extra":1}]"#;
    let problem = spec
        .check(list, &respond(200, Some("application/json"), body))
        .unwrap_err();
    for part in ["/0/id: ", "/0/nick: ", "'extra' was unexpected"] {
        assert!(problem.contains(part), "no {part} in {problem}");
    }
    assert!(!problem.contains("password"), "{problem}");
}

#[test]
fn media_ranges_are_tried_from_the_most_specific() {
    let spec = spec();
    let Found::Operation(create) = spec.find("POST", "http://x/users") else {
        panic!("not found")
    };
    let plain = respond(400, Some("Text/Plain; charset=utf-8"), "no");
    assert_eq!(
        spec.check(create, &plain),
        Ok("400 Text/Plain; charset=utf-8".into())
    );
}

#[test]
fn a_response_without_a_body_by_definition_needs_none() {
    let spec = spec();
    let get = spec.by_id("getUser").unwrap();
    let mut head = respond(200, Some("application/json"), "");
    head.method = "HEAD".into();
    assert_eq!(spec.check(get, &head), Ok("200".into()));
}

#[test]
fn the_dialect_follows_the_version() {
    let nullable = json!({ "type": "string", "nullable": true });
    let union = json!({ "type": ["string", "null"] });
    let constant = json!({ "const": 1 });
    for (version, schema, body, matches) in [
        ("3.0.0", &nullable, Value::Null, true),
        ("3.0.0", &nullable, json!(1), false),
        ("3.1.0", &nullable, Value::Null, false),
        ("3.1.0", &union, Value::Null, true),
        ("3.2.0", &constant, json!(2), false),
        // Draft 4 has no `const`.
        ("3.0.0", &constant, json!(2), true),
        ("3.1.0", &json!(false), json!(1), false),
        ("3.1.0", &json!(true), json!(1), true),
    ] {
        let result = check_schema(version, schema.clone(), body);
        assert_eq!(result.is_ok(), matches, "{version} {schema}: {result:?}");
    }
}

#[test]
fn formats_are_checked_in_every_version() {
    let id = "9f1b6c1e-7a57-4c2e-9d3e-0b8f0a4c1d2e";
    for version in ["3.0.3", "3.1.0"] {
        for (format, good, bad) in [
            ("uuid", id, "9f1b6c1e7a574c2e9d3e0b8f0a4c1d2e"),
            ("date", "2024-02-29", "2023-02-29"),
            ("date", "2024-01-01", "2024-1-1"),
            ("date-time", "2024-01-01T00:00:00Z", "2024-01-01"),
            ("email", "a@x.test", "a"),
        ] {
            let schema = json!({ "type": "string", "format": format });
            let good = check_schema(version, schema.clone(), json!(good));
            assert!(good.is_ok(), "{version} {format}: {good:?}");
            let bad = check_schema(version, schema, json!(bad));
            assert!(bad.is_err(), "{version} {format}");
        }
        // One of the API's own says nothing.
        let own = json!({ "type": "string", "format": "phone" });
        assert!(check_schema(version, own, json!("x")).is_ok());
    }
}

#[test]
fn nullable_reaches_through_references() {
    let schema = json!({ "$ref": "#/components/schemas/Node", "nullable": true });
    assert!(check_schema("3.0.0", schema.clone(), Value::Null).is_ok());
    assert!(check_schema("3.0.0", schema.clone(), json!({ "name": "a" })).is_ok());
    assert!(check_schema("3.0.0", schema, json!({})).is_err());
}

#[test]
fn a_schema_may_refer_to_itself() {
    let schema = json!({ "$ref": "#/components/schemas/Node" });
    let good = json!({ "name": "a", "next": { "name": "b" } });
    assert!(check_schema("3.1.0", schema.clone(), good).is_ok());
    let bad = json!({ "name": "a", "next": { "name": "b", "next": {} } });
    let problem = check_schema("3.1.0", schema, bad).unwrap_err();
    assert!(problem.contains("/next/next: "), "{problem}");
}

#[test]
fn a_property_may_be_called_like_a_keyword() {
    let schema = json!({
        "type": "object",
        "properties": {
            "id": { "type": "integer" },
            "$ref": { "type": "integer" },
            "example": { "type": "integer" }
        }
    });
    assert!(check_schema("3.0.0", schema.clone(), json!({ "id": 1 })).is_ok());
    for name in ["id", "$ref", "example"] {
        let result = check_schema("3.0.0", schema.clone(), json!({ name: "x" }));
        assert!(result.is_err(), "{name}");
    }
}

#[test]
fn a_schema_that_cannot_be_used_says_why() {
    for (schema, expected) in [
        (json!({ "type": "text" }), "is not valid under any"),
        (
            json!({ "$ref": "#/components/schemas/None" }),
            "`$ref: #/components/schemas/None` leads to nothing",
        ),
        (json!({ "$ref": 1 }), "a `$ref` is not text"),
        (json!({ "$ref": "#user" }), "`$ref: #user` names an anchor"),
        (
            json!({ "$ref": "https://x.test/a.json" }),
            "is a URL, which is not fetched",
        ),
        (
            json!({ "$ref": "missing.yaml#/User" }),
            "missing.yaml cannot be read",
        ),
    ] {
        let problem = check_schema("3.1.0", schema, json!(1)).unwrap_err();
        let start = "the schema of the 200 response cannot be used: ";
        assert!(problem.starts_with(start), "{problem}");
        assert!(problem.contains(expected), "{problem}");
    }
}

#[test]
fn a_document_that_cannot_be_used_says_why() {
    for (text, expected) in [
        ("swagger: '2.0'", "is Swagger 2.0"),
        ("openapi: 4.0.0", "is OpenAPI 4.0.0"),
        ("openapi: 30.0.0", "is OpenAPI 30.0.0"),
        ("info: {}", "has no `openapi: 3.x` version"),
        ("[", "is not JSON or YAML"),
        ("openapi: 3.1.0\n? [a]\n: 1", "has a key that is not text"),
        (
            "openapi: 3.1.0\npaths: { /a: { get: { responses: { 200: { $ref: '#/no' } } } } }",
            "GET /a: `$ref: #/no` leads to nothing",
        ),
        (
            "openapi: 3.1.0\npaths: { /a: { $ref: '#/paths/~1a' } }",
            "path /a: a `$ref` leads back to itself",
        ),
    ] {
        let problem = read(text).unwrap_err();
        assert!(problem.contains(expected), "{text}: {problem}");
    }
    // Without paths there is nothing to match, which is no error.
    assert!(read("openapi: 3.1.0").unwrap().operations().is_empty());
}

#[test]
fn a_document_in_several_files_is_read_whole_and_again_when_one_changes() {
    let dir = TempDir::new().unwrap();
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    };
    let root = write(
        "openapi.yaml",
        "openapi: 3.0.0\npaths:\n  /u: { $ref: 'paths/u.yaml' }\n",
    );
    write(
        "paths/u.yaml",
        "get: { responses: { 200: { content: { application/json: { schema: { $ref: '../schemas/u.json#/User' } } } } } }",
    );
    write(
        "schemas/u.json",
        r##"{ "User": { "type": "object", "properties": { "id": { "$ref": "#/Id" } } }, "Id": { "type": "string" } }"##,
    );
    let response = respond(200, Some("application/json"), r#"{"id":1}"#);

    let spec = Spec::load(&root).unwrap();
    assert_eq!(spec.files().count(), 3);
    assert!(spec.check(0, &response).is_err());
    assert!(Arc::ptr_eq(&spec, &Spec::load(&root).unwrap()));

    write(
        "schemas/u.json",
        r##"{ "User": { "properties": { "id": { "$ref": "#/Id" } } }, "Id": { "type": "integer" } }"##,
    );
    let changed = Spec::load(&root).unwrap();
    assert!(changed.check(0, &response).is_ok());

    std::fs::remove_file(&root).unwrap();
    let error = Spec::load(&root).unwrap_err().to_string();
    assert!(
        error.starts_with("Config error: OpenAPI document "),
        "{error}"
    );
    assert!(error.contains("cannot be read"), "{error}");
}

#[test]
fn percent_encoding_is_undone_where_it_is_valid() {
    for (text, expected) in [
        ("a%20b", "a b"),
        ("100%", "100%"),
        ("%zz", "%zz"),
        ("%ff", "%ff"),
    ] {
        assert_eq!(document::percent_decode(text), expected);
    }
}

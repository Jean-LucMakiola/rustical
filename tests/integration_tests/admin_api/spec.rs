//! As much of `OpenAPI` as `openapi.json` uses. Anything else in it is an error, so that nothing
//! is silently not checked.
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// What the answers of the tests contained
#[derive(Default)]
pub struct Seen {
    /// Operation, status and error code
    pub answers: BTreeSet<(String, u16, Option<String>)>,
    /// Properties and enum values that occurred, as `Schema.property` and `Schema=value`
    pub responses: BTreeSet<String>,
    pub requests: BTreeSet<String>,
}

pub struct Spec(pub Value);

const METHODS: &[&str] = &["get", "put", "post", "patch", "delete"];

impl Spec {
    pub fn load() -> Self {
        Self(serde_json::from_str(include_str!("../../../crates/admin_api/openapi.json")).unwrap())
    }

    /// Path, method and operation
    pub fn operations(&self) -> Vec<(&str, &str, &Map<String, Value>)> {
        let paths = self.0["paths"].as_object().unwrap();
        paths
            .iter()
            .flat_map(|(path, item)| {
                item.as_object()
                    .unwrap()
                    .iter()
                    .filter(|(method, _)| *method != "parameters")
                    .map(move |(method, operation)| {
                        assert!(METHODS.contains(&method.as_str()), "{method}");
                        (
                            path.as_str(),
                            method.as_str(),
                            operation.as_object().unwrap(),
                        )
                    })
            })
            .collect()
    }

    /// Everything the answers can be
    pub fn documented_answers(&self) -> BTreeSet<(String, u16, Option<String>)> {
        self.operations()
            .into_iter()
            .flat_map(|(_, _, operation)| {
                let id = operation["operationId"].as_str().unwrap();
                let responses = operation["responses"].as_object().unwrap();
                responses.iter().flat_map(move |(status, response)| {
                    let status = status.parse().unwrap();
                    response.get("x-error-codes").map_or_else(
                        || vec![(id.to_owned(), status, None)],
                        |codes| {
                            let codes = codes.as_array().unwrap().iter();
                            codes
                                .map(|code| {
                                    let code = code.as_str().unwrap().to_owned();
                                    (id.to_owned(), status, Some(code))
                                })
                                .collect()
                        },
                    )
                })
            })
            .collect()
    }

    fn resolve<'a>(&'a self, value: &'a Value) -> (Option<&'a str>, &'a Value) {
        value.get("$ref").map_or((None, value), |reference| {
            let pointer = reference.as_str().unwrap().strip_prefix('#').unwrap();
            let resolved = self.0.pointer(pointer).expect(pointer);
            (pointer.rsplit('/').next(), resolved)
        })
    }

    fn find(&self, method: &str, path: &str) -> Option<&Map<String, Value>> {
        let segments: Vec<_> = path.split('/').collect();
        self.operations()
            .into_iter()
            .find(|(template, template_method, _)| {
                let template: Vec<_> = template.split('/').collect();
                template_method.eq_ignore_ascii_case(method)
                    && template.len() == segments.len()
                    && template
                        .iter()
                        .zip(&segments)
                        .all(|(template, segment)| template.starts_with('{') || template == segment)
            })
            .map(|(_, _, operation)| operation)
    }

    pub fn check(
        &self,
        seen: &mut Seen,
        (method, path): (&str, &str),
        sent: &[u8],
        status: u16,
        body: &Value,
    ) {
        let context = format!("{method} {path}: {status} {body}");
        let code = body.get("code").map(|code| {
            assert!(
                self.validate(
                    &serde_json::json!({"$ref": "#/components/schemas/Error"}),
                    body,
                    &mut BTreeSet::new()
                )
                .is_ok(),
                "{context}"
            );
            code.as_str().unwrap().to_owned()
        });
        assert_eq!(code.is_some(), status >= 400, "{context}");
        let Some(operation) = self.find(method, path) else {
            assert!(
                matches!(
                    code.as_deref(),
                    Some("no_such_route" | "method_not_allowed" | "unauthorized")
                ),
                "{context}"
            );
            return;
        };
        let response = &operation["responses"][status.to_string()];
        assert!(response.is_object(), "not described: {context}");
        if let Some(code) = &code {
            assert!(
                response["x-error-codes"]
                    .as_array()
                    .unwrap()
                    .contains(&Value::from(code.as_str())),
                "not described: {context}"
            );
        }
        if let Some(content) = response.get("content") {
            self.validate(
                &content["application/json"]["schema"],
                body,
                &mut seen.responses,
            )
            .unwrap_or_else(|error| panic!("{error}: {context}"));
        } else {
            assert!(body.is_null(), "{context}");
        }
        if status < 400 {
            if let Some(request) = operation.get("requestBody") {
                let sent = serde_json::from_slice(sent).unwrap();
                self.validate(
                    &request["content"]["application/json"]["schema"],
                    &sent,
                    &mut seen.requests,
                )
                .unwrap_or_else(|error| panic!("accepted {sent}, although {error}: {context}"));
            } else {
                assert!(sent.is_empty(), "{context}");
            }
        }
        let id = operation["operationId"].as_str().unwrap().to_owned();
        seen.answers.insert((id, status, code));
    }

    pub fn validate(
        &self,
        schema: &Value,
        value: &Value,
        seen: &mut BTreeSet<String>,
    ) -> Result<(), String> {
        let (name, schema) = self.resolve(schema);
        let schema = schema.as_object().unwrap();
        let wrong = |what: &str| Err(format!("{value} {what}"));
        for keyword in schema.keys() {
            assert!(
                [
                    "type",
                    "description",
                    "required",
                    "additionalProperties",
                    "minProperties",
                    "properties",
                    "items",
                    "enum",
                    "minLength",
                    "maxLength",
                    "format",
                    "default"
                ]
                .contains(&keyword.as_str()),
                "the test cannot check {keyword}"
            );
        }
        match schema["type"].as_str().unwrap() {
            "object" => {
                let Some(object) = value.as_object() else {
                    return wrong("is not an object");
                };
                assert_eq!(schema["additionalProperties"], false);
                let properties = schema["properties"].as_object().unwrap();
                for required in schema
                    .get("required")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let required = required.as_str().unwrap();
                    assert!(properties.contains_key(required));
                    if !object.contains_key(required) {
                        return wrong(&format!("has no {required}"));
                    }
                }
                if schema
                    .get("minProperties")
                    .is_some_and(|min| (object.len() as u64) < min.as_u64().unwrap())
                {
                    return wrong("has too few properties");
                }
                for (key, value) in object {
                    let Some(property) = properties.get(key) else {
                        return wrong(&format!("has an unknown {key}"));
                    };
                    self.validate(property, value, seen)?;
                    seen.insert(format!("{}.{key}", name.unwrap()));
                }
            }
            "array" => {
                let Some(array) = value.as_array() else {
                    return wrong("is not an array");
                };
                for item in array {
                    self.validate(&schema["items"], item, seen)?;
                }
            }
            "boolean" if value.is_boolean() => {}
            "string" => {
                let Some(string) = value.as_str() else {
                    return wrong("is not a string");
                };
                if let Some(values) = schema.get("enum") {
                    if !values.as_array().unwrap().contains(value) {
                        return wrong("is not in the enum");
                    }
                    seen.insert(format!("{}={string}", name.unwrap()));
                }
                let length = string.chars().count() as u64;
                if schema
                    .get("minLength")
                    .is_some_and(|min| length < min.as_u64().unwrap())
                    || schema
                        .get("maxLength")
                        .is_some_and(|max| length > max.as_u64().unwrap())
                {
                    return wrong("has the wrong length");
                }
                if let Some(format) = schema.get("format") {
                    assert_eq!(format, "date-time");
                    if chrono::DateTime::parse_from_rfc3339(string).is_err() {
                        return wrong("is not a date-time");
                    }
                }
            }
            _ => return wrong("has the wrong type"),
        }
        Ok(())
    }

    /// All properties and enum values below a schema, named as in [`Seen`]
    pub fn properties(&self, schema: &Value, found: &mut BTreeSet<String>) {
        let (name, schema) = self.resolve(schema);
        for (key, property) in schema
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            found.insert(format!("{}.{key}", name.unwrap()));
            self.properties(property, found);
        }
        if let Some(items) = schema.get("items") {
            self.properties(items, found);
        }
        for value in schema
            .get("enum")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            found.insert(format!("{}={}", name.unwrap(), value.as_str().unwrap()));
        }
    }
}

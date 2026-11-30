use crate::LanguageRegistry;

fn extract_js(source: &str) -> Vec<String> {
    let registry = LanguageRegistry::new();
    let symbols = registry.extract_from_file("test.js", source.as_bytes());
    symbols.into_iter().map(|s| s.name).collect()
}

fn extract_ts(source: &str) -> Vec<String> {
    let registry = LanguageRegistry::new();
    let symbols = registry.extract_from_file("test.ts", source.as_bytes());
    symbols.into_iter().map(|s| s.name).collect()
}

#[test]
fn extracts_commonjs_exports_dot_name() {
    let names = extract_js("exports.application = require('./application');");
    assert!(names.contains(&"application".to_string()), "got: {names:?}");
}

#[test]
fn extracts_commonjs_exports_multiple() {
    let source = r#"
exports.Route = Route;
exports.Router = Router;
exports.query = query;
"#;
    let names = extract_js(source);
    assert!(names.contains(&"Route".to_string()), "got: {names:?}");
    assert!(names.contains(&"Router".to_string()), "got: {names:?}");
    assert!(names.contains(&"query".to_string()), "got: {names:?}");
}

#[test]
fn extracts_prototype_method() {
    let source = r#"
Router.prototype.route = function route(path) {};
Router.prototype.use = function use(fn) {};
"#;
    let names = extract_js(source);
    assert!(names.contains(&"route".to_string()), "got: {names:?}");
    assert!(names.contains(&"use".to_string()), "got: {names:?}");
}

#[test]
fn extracts_var_function_expression() {
    let source = "var createApplication = function() { return app; };";
    let names = extract_js(source);
    assert!(
        names.contains(&"createApplication".to_string()),
        "got: {names:?}"
    );
}

#[test]
fn extracts_function_declaration() {
    let source = "function createApplication() { return {}; }";
    let names = extract_js(source);
    assert!(
        names.contains(&"createApplication".to_string()),
        "got: {names:?}"
    );
}

#[test]
fn extracts_const_arrow_function() {
    let source = "const handler = () => { return 42; };";
    let names = extract_js(source);
    assert!(names.contains(&"handler".to_string()), "got: {names:?}");
}

#[test]
fn extracts_typescript_class_and_methods() {
    let source = r#"
export class AuthService {
    validateUser(token: string): boolean { return true; }
    getProfile(): Profile { return {}; }
}
"#;
    let names = extract_ts(source);
    assert!(names.contains(&"AuthService".to_string()), "got: {names:?}");
    assert!(
        names.contains(&"validateUser".to_string()),
        "got: {names:?}"
    );
    assert!(names.contains(&"getProfile".to_string()), "got: {names:?}");
}

#[test]
fn express_like_commonjs_full_example() {
    let source = r#"
var EventEmitter = require('events').EventEmitter;
var mixin = require('merge-descriptors');
var proto = require('./application');
var Route = require('./router/route');
var Router = require('./router');

exports.application = proto;
exports.request = req;
exports.response = res;
exports.Route = Route;
exports.Router = Router;

function createApplication() {
    var app = function(req, res, next) {};
    return app;
}
"#;
    let names = extract_js(source);
    assert!(names.contains(&"application".to_string()), "got: {names:?}");
    assert!(names.contains(&"request".to_string()), "got: {names:?}");
    assert!(names.contains(&"response".to_string()), "got: {names:?}");
    assert!(names.contains(&"Route".to_string()), "got: {names:?}");
    assert!(names.contains(&"Router".to_string()), "got: {names:?}");
    assert!(
        names.contains(&"createApplication".to_string()),
        "got: {names:?}"
    );
}

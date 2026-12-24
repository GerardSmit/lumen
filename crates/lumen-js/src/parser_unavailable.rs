//! Source entry points in a native-only runtime always reject compilation.
use crate::ast::{Function, LazyBody, Stmt};
pub use crate::parser_support::*;

fn unavailable<T>() -> Result<T, ParseError> {
    Err(ParseError::unavailable(crate::native_ops::DYNAMIC_CODE))
}

pub fn with_eager_bodies<R>(f: impl FnOnce() -> R) -> R {
    f()
}
pub(crate) fn keeping_bodies<R>(_: bool, f: impl FnOnce() -> R) -> R {
    f()
}
pub fn last_error_span() -> (u32, u32) {
    (0, 0)
}
pub(crate) fn ts_error_span() -> Option<(u32, u32)> {
    None
}
pub fn error_code(_: &str) -> &'static str {
    "ERR_INVALID_TYPESCRIPT_SYNTAX"
}
pub fn parse_script(_: &str, _: bool) -> Result<Vec<Stmt>, ParseError> {
    unavailable()
}
pub(crate) fn parse_classic_script(_: &str) -> Result<(Vec<Stmt>, bool), ParseError> {
    unavailable()
}
pub(crate) fn parse_classic_script_shared(_: crate::srctext::Src) -> Result<(Vec<Stmt>, bool), ParseError> {
    unavailable()
}
pub fn parse_script_lazy(_: &str) -> Result<Vec<Stmt>, ParseError> {
    unavailable()
}
pub fn parse_dynamic_function(_: &str) -> Result<Vec<Stmt>, ParseError> {
    unavailable()
}
pub fn parse_dynamic_function_shared(_: crate::srctext::Src) -> Result<Vec<Stmt>, ParseError> {
    unavailable()
}
pub fn parse_script_eval(
    _: &str,
    _: bool,
    _: bool,
    _: bool,
    _: &[String],
) -> Result<Vec<Stmt>, ParseError> {
    unavailable()
}
pub fn parse_module(_: &str) -> Result<Vec<Stmt>, ParseError> {
    unavailable()
}
pub fn parse_module_ts(_: &str) -> Result<Vec<Stmt>, ParseError> {
    unavailable()
}
pub fn parse_module_jsx(_: &str, _: bool, _: &JsxOptions) -> Result<Vec<Stmt>, ParseError> {
    unavailable()
}
pub fn parse_cjs_function(_: &str, _: &[&str], _: bool) -> Result<Function, ParseError> {
    unavailable()
}
pub(crate) fn parse_cjs_function_jsx(
    _: &str,
    _: &[&str],
    _: bool,
    _: Option<&JsxOptions>,
) -> Result<Function, ParseError> {
    unavailable()
}
pub fn parse_lazy_body(_: &LazyBody, _: &Function) -> Result<Vec<Stmt>, ParseError> {
    unavailable()
}
pub fn strip_types(_: &str) -> Result<String, (ParseError, Option<(u32, u32)>)> {
    unavailable().map_err(|error| (error, None))
}

#[cfg(test)]
mod tests {
    use crate::{check_script_syntax, check_syntax, module_requests, Engine};

    #[test]
    fn source_entry_points_fail_without_side_effects() {
        let mut engine = Engine::new();
        let err = engine.eval("globalThis.called = true", false).err().unwrap();
        assert!(err.message.contains("unavailable"));
        for result in [
            check_script_syntax("42"),
            check_syntax("return 42", false),
            check_syntax("export default 42", true),
            module_requests("import './side-effect.js'").map(drop),
        ] {
            let error = result.unwrap_err();
            assert_eq!(error.message, err.message);
            assert!(!error.at_eof);
        }
    }
}

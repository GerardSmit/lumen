use lumen_host::performance_timeline::{INITIALIZER, SNAPSHOT};
use lumen_js::{Engine, embed::Value};

#[test]
fn html_and_web_consume_the_host_timeline() {
    let html = lumen_html_js::performance_extension();
    assert_eq!(html.js_init, INITIALIZER);
    assert_eq!(html.js_init_snapshot.map(<[u8]>::as_ptr), SNAPSHOT.map(<[u8]>::as_ptr));
}

#[test]
fn native_dom_exposes_only_selected_rendering_services() {
    let mut engine = Engine::new();
    let _realm = lumen_html_js::install(engine.ctx(), "<body><div id=target></div>", 64).unwrap();
    let ctx = engine.ctx();
    let global = ctx.global_object();
    for (name, enabled) in [
        ("Document", true),
        ("HTMLCanvasElement", cfg!(feature = "image")),
        ("ViewTransition", cfg!(feature = "image")),
        ("TextMetrics", cfg!(all(feature = "image", feature = "text"))),
        ("FontFace", cfg!(feature = "text")),
        ("FontFaceSet", cfg!(feature = "text")),
        ("setTimeout", cfg!(feature = "timers")),
    ] {
        let value = ctx.member_get(&global, name).ok().expect("read native global");
        assert_eq!(value.is_callable(), enabled, "{name}");
    }
    let document = ctx.member_get(&global, "document").ok().expect("read document");
    let fonts = ctx.member_get(&document, "fonts").ok().expect("read document.fonts");
    assert_eq!(matches!(fonts, Value::Undefined), !cfg!(feature = "text"));
    let editing = ctx.member_get(&document, "execCommand").ok().expect("read document.execCommand");
    assert_eq!(editing.is_callable(), cfg!(feature = "compiler"));
}

use lumen_bind::Methods;
use lumen_js::embed::JsHost;

#[lumen_bind::class]
struct Services {}

#[lumen_bind::methods]
impl Services {
    #[cfg(all())]
    #[getter]
    fn enabled(&self) -> bool { true }

    #[cfg(all())]
    #[cfg(any())]
    #[method]
    fn unavailable(&self, _resource: RemovedResource) -> RemovedResult { unreachable!() }

    #[cfg(any())]
    #[constant]
    const REMOVED: RemovedType = unreachable!();

    #[cfg(all())]
    #[constant]
    const AVAILABLE: u32 = 1;
}

#[test]
fn cfg_gates_generated_items_and_host_bounds_together() {
    let mut methods = Vec::new();
    <Services as Methods<JsHost>>::members(&mut methods);
    assert_eq!(methods.len(), 1);
    assert_eq!(methods[0].desc.name, "enabled");
    let mut constants = Vec::new();
    <Services as Methods<JsHost>>::constants(&mut constants);
    assert_eq!(constants.len(), 1);
    assert_eq!(constants[0].name, "AVAILABLE");
}

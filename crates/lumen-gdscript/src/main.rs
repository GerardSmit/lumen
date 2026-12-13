//! `lumen-gdscript`: run a GDScript file, or a script as Godot's test runner does (see
//! `lumen_gdscript::cli`).

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = lumen_os::thread::run_on_main_stack("lumen-gdscript", move || lumen_gdscript::cli::run(&args));
    std::process::exit(code.unwrap_or(101));
}

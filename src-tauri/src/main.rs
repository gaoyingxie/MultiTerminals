//! Production entry point for MultiTerminals (GPUI native shell).
//!
//! The real window lives in `mt-gpui-app`; this package exists so the release
//! binary has the name the installer, npm CLI and docs expect:
//! `multiterminals.exe`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("usage: multiterminals [--smoke]");
        println!("  (no args)  open the MultiTerminals GPUI window shell");
        println!("  --smoke    render the first frame, print a summary and exit");
        println!("             (use with MT_HEADLESS=1 to run without showing a window)");
        return;
    }
    mt_gpui_app::app::run(args.iter().any(|arg| arg == "--smoke"));
}

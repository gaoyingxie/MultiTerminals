//! Production entry point for MultiTerminals (GPUI native shell).
//!
//! The real window lives in `mt-gpui-app`; this package exists so the release
//! binary has the name the installer, npm CLI and docs expect:
//! `multiterminals.exe`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use mt_gpui_app::mt_core;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Stay ahead of GPUI / D3D11 / DirectWrite initialization: --agent-host is
    // the headless background host that shares this binary under a renamed copy.
    if args.iter().any(|arg| arg == "--agent-host") {
        // Route /v1/browser/* on the host's orchestration HTTP server to the UI window process.
        mt_gpui_app::install_browser_host_proxy(&args);
        std::process::exit(mt_core::agent_host::run_from_args(&args));
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("usage: multiterminals [--smoke]");
        println!("  (no args)  open the MultiTerminals GPUI window shell");
        println!("  --smoke    render the first frame, print a summary and exit");
        println!("             (use with MT_HEADLESS=1 to run without showing a window)");
        return;
    }
    mt_gpui_app::app::run(args.iter().any(|arg| arg == "--smoke"));
}

use mt_gpui_app::app;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("usage: multiterminals-gpui [--smoke]");
        println!("  (no args)  open the MultiTerminals GPUI window shell");
        println!("  --smoke    render the first frame, print a summary and exit");
        println!("             (use with MT_HEADLESS=1 to run without showing a window)");
        return;
    }
    app::run(args.iter().any(|arg| arg == "--smoke"));
}

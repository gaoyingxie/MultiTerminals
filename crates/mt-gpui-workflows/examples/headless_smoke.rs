//! Headless smoke example: exercises templates -> run snapshot -> canvas
//! selection and artifact read against a real on-disk engine fixture, with no
//! GPU, window or real agent session.
//!
//! Run with: `MT_HEADLESS=1 cargo run -p mt-gpui-workflows --example headless_smoke`

use mt_gpui_workflows::headless::run_headless_smoke;

fn main() {
    let headless = std::env::var("MT_HEADLESS").as_deref() == Ok("1");
    if !headless {
        eprintln!("note: set MT_HEADLESS=1 to confirm this is a headless smoke run");
    }
    match run_headless_smoke() {
        Ok(report) => {
            println!(
                "[workflows-smoke] templates: {} total ({} built-in), preview steps: {}, preview has runs: {}",
                report.total_templates,
                report.builtin_templates,
                report.template_preview_steps,
                report.template_preview_has_runs
            );
            println!(
                "[workflows-smoke] run {}: {:?}, canvas {} steps / {} step-runs, selected {:?} ({:?})",
                report.run_id,
                report.run_status,
                report.canvas_steps,
                report.canvas_step_runs,
                report.selected_step_id,
                report.selected_kind
            );
            println!(
                "[workflows-smoke] layout: {} nodes, {} edges, {}x{}, gate_ready={}",
                report.layout_nodes,
                report.layout_edges,
                report.flow_width,
                report.flow_height,
                report.gate_ready
            );
            println!(
                "[workflows-smoke] artifacts: {} (preview {} bytes, starts with {:?})",
                report.artifacts,
                report.artifact_preview.len(),
                report.artifact_preview.chars().take(14).collect::<String>()
            );
            println!("[workflows-smoke] ok");
        }
        Err(err) => {
            eprintln!("[workflows-smoke] failed: {err}");
            std::process::exit(1);
        }
    }
}

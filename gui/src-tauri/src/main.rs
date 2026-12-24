// Prevents an extra console window on Windows in release desktop builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--web") {
        let mut port: u16 = 4747;
        let mut open_browser = true;
        let mut allowed_host: Option<String> = None;
        let mut i = 0;
        while i < args.len() {
            if (args[i] == "--port" || args[i] == "-p") && i + 1 < args.len() {
                if let Ok(p) = args[i + 1].parse::<u16>() {
                    port = p;
                }
                i += 1;
            } else if args[i] == "--allowed-host" && i + 1 < args.len() {
                allowed_host = Some(args[i + 1].clone());
                i += 1;
            } else if args[i] == "--no-open" {
                open_browser = false;
            }
            i += 1;
        }
        let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
        if let Err(e) = rt.block_on(bitrate_destroyer_web::serve_with_host(
            port,
            open_browser,
            allowed_host,
        )) {
            eprintln!("Failed to start HOLD-LINE 2006 web mode: {e}");
            std::process::exit(1);
        }
        return;
    }

    bitrate_destroyer_gui_lib::run();
}

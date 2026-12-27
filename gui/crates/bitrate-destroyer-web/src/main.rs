//! Standalone local web server entrypoint for HOLD-LINE 2006.

#[tokio::main]
async fn main() {
    let mut port: u16 = 4747;
    let mut open_browser = true;
    let mut allowed_host: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "Usage: bitrate-destroyer-web [--port PORT] [--allowed-host HOST] [--no-open]"
                );
                return;
            }
            "--port" | "-p" => {
                let Some(val) = args.next() else {
                    eprintln!("error: missing value for {arg}");
                    std::process::exit(2);
                };
                match val.parse::<u16>() {
                    Ok(p) => port = p,
                    Err(_) => {
                        eprintln!("error: invalid port '{val}' (expected 0..=65535)");
                        std::process::exit(2);
                    }
                }
            }
            "--allowed-host" => {
                let Some(val) = args.next() else {
                    eprintln!("error: missing value for --allowed-host");
                    std::process::exit(2);
                };
                if val.trim().is_empty() {
                    eprintln!("error: --allowed-host cannot be empty");
                    std::process::exit(2);
                }
                allowed_host = Some(val);
            }
            "--no-open" => open_browser = false,
            other => {
                eprintln!("error: unknown argument '{other}'. Use --help for usage.");
                std::process::exit(2);
            }
        }
    }

    if let Err(e) = bitrate_destroyer_web::serve_with_host(port, open_browser, allowed_host).await {
        eprintln!("Failed to start HOLD-LINE 2006 web server: {e}");
        std::process::exit(1);
    }
}

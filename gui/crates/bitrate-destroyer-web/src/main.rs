//! Standalone local web server entrypoint for HOLD-LINE 2006.

#[tokio::main]
async fn main() {
    let mut port: u16 = 4747;
    let mut open_browser = true;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" | "-p" => {
                if let Some(val) = args.next() {
                    if let Ok(p) = val.parse::<u16>() {
                        port = p;
                    }
                }
            }
            "--no-open" => open_browser = false,
            _ => {}
        }
    }

    if let Err(e) = bitrate_destroyer_web::serve(port, open_browser).await {
        eprintln!("Failed to start HOLD-LINE 2006 web server: {e}");
        std::process::exit(1);
    }
}

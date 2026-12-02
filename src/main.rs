mod cgi;
mod config;
mod connection;
mod error;
mod http;
mod router;
mod server;
mod session;

fn main() {
    env_logger::init();

    let config_path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "config.yaml".to_string());

    let config = config::Config::load(&config_path).unwrap_or_else(|e| {
        eprintln!("Configuration error: {e}");
        std::process::exit(1);
    });

    if let Err(errors) = config.validate() {
        eprintln!("Configuration validation failed:");
        for err in &errors {
            eprintln!("  - {err}");
        }
        std::process::exit(1);
    }

    log::info!("Configuration loaded from {config_path}");

    let mut server = server::Server::new(config).unwrap_or_else(|e| {
        eprintln!("Server initialization error: {e}");
        std::process::exit(1);
    });

    server.run();
}

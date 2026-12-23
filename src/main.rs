use std::env;

use plainstats::{App, Config, backups, config, db, health, router, volume};

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("plainstats: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<_> = env::args().skip(1).collect();
    let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        [] => serve().await,
        ["backup", target] => {
            db::back_up(&Config::load()?.database, target)?;
            println!("Saved a copy of the database as {target}");
            Ok(())
        }
        // For Docker, which only needs the exit code.
        ["health"] => Ok(health::check(&Config::load()?.address)?),
        _ => {
            Err("use it without arguments to start the server, or: plainstats backup <file>, plainstats health".into())
        }
    }
}

async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::load()?;
    if config::requires_volume() {
        volume::check(&config.database)?;
    }
    let address = config.address.clone();
    let app = App::new(config)?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    println!("Dashboard: http://{}/", listener.local_addr()?);

    tokio::spawn(backups::keep_schedule(app.clone()));
    axum::serve(listener, router(app))
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

async fn shutdown() {
    let interrupt = async { tokio::signal::ctrl_c().await.expect("Ctrl+C handler") };
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            () = interrupt => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    interrupt.await;
}

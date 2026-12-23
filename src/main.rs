use plainstats::{App, Config, db::Database, router};

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("plainstats: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::from_env()?;
    let database = Database::open(&config.database)?;
    let listener = tokio::net::TcpListener::bind(&config.address).await?;
    println!("Dashboard: http://{}/", listener.local_addr()?);
    println!("Accepting events for the namespace '{}'", config.namespace);

    axum::serve(listener, router(App::new(config, database)))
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

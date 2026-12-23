use plainstats::{App, Config, router};

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("plainstats: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::load()?;
    let address = config.address.clone();
    let app = App::new(config)?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    println!("Dashboard: http://{}/", listener.local_addr()?);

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

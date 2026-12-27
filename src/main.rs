use std::{
    env,
    io::{self, IsTerminal},
    net::SocketAddr,
    time::Duration,
};

use plainstats::{App, Config, apps, backups, config, db, health, router, updates, volume};

/// How long devices and browsers may take to finish their requests when the server stops. Docker waits for 10 seconds.
const FINISH_REQUESTS: Duration = Duration::from_secs(5);

fn main() {
    let runtime = tokio::runtime::Runtime::new().expect("the system provides threads");
    let result = runtime.block_on(run());
    // Without waiting for a backup, which can take minutes. The next start deletes what is left of it.
    runtime.shutdown_timeout(Duration::from_secs(1));
    if let Err(error) = result {
        eprintln!("plainstats: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<_> = env::args().skip(1).collect();
    let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        [] => serve().await,
        ["backup", "-"] => {
            if io::stdout().is_terminal() {
                return Err("the backup would be written to the terminal. Add: > backup.db".into());
            }
            Ok(backups::export(&Config::load()?.database, &mut io::stdout().lock())?)
        }
        ["backup", target] => {
            db::back_up(&Config::load()?.database, target)?;
            println!("Saved a copy of the database as {target}");
            Ok(())
        }
        ["check", "-"] => {
            let file = backups::receive(&Config::load()?.database, &mut io::stdin().lock())?;
            println!("The backup is fine: {}", backups::describe(&db::check(file.path())?));
            Ok(())
        }
        ["check", file] => {
            let contents = db::check(file).map_err(|error| format!("{file}: {error}"))?;
            println!("The backup is fine: {}", backups::describe(&contents));
            Ok(())
        }
        ["restore", source] => {
            let database = Config::load()?.database;
            let restored = if source == "-" {
                let file = backups::receive(&database, &mut io::stdin().lock())?;
                backups::restore_file(&database, file.path())?
            } else {
                backups::restore_file(&database, source)?
            };
            println!("{restored}");
            Ok(())
        }
        // For Docker, which only needs the exit code.
        ["health"] => Ok(health::check(&Config::load()?.address)?),
        _ => Err("use it without arguments to start the server, or:\n\
                  plainstats backup <file>   save a copy of the database\n\
                  plainstats check <file>    look for damage in a backup\n\
                  plainstats restore <file>  replace the database with a backup\n\
                  plainstats health          ask the server whether it works\n\
                  With - as the file, a backup is written to the output or read from the input."
            .into()),
    }
}

async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::load()?;
    if config::requires_volume() {
        volume::check(&config.database)?;
    }
    let address = config.address.clone();
    let notifications = config.notifications;
    let update_check = config.update_check;
    let app = App::new(config)?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    tokio::spawn({
        let app = app.clone();
        async move { backups::clean_up(&app).await }
    });
    println!("Dashboard: http://{}/", listener.local_addr()?);

    tokio::spawn(backups::keep_schedule(app.clone()));
    // Also handles unfinished deletions brought back by a CLI restore.
    tokio::spawn(apps::keep_deleting_events(app.clone()));
    if notifications {
        tokio::spawn(plainstats::notifications::keep_schedule(app.clone()));
    }
    if update_check {
        tokio::spawn(updates::keep_checking());
    }
    let (stop, is_stopping) = tokio::sync::oneshot::channel();
    let server = axum::serve(
        listener,
        router(app).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        shutdown().await;
        let _ = stop.send(());
    });
    let too_late = async {
        let _ = is_stopping.await;
        tokio::time::sleep(FINISH_REQUESTS).await;
    };
    tokio::select! {
        result = server => result?,
        // Such as the download of a backup, or a device that lost its connection.
        () = too_late => eprintln!("Stopped before all requests were finished"),
    }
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

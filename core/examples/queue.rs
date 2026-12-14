use download_manager_core::{DownloadId, DownloadManager, ManagerConfig, ManagerError};
use std::{env, error::Error, ffi::OsString, io};

fn main() -> Result<(), Box<dyn Error>> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let [directory, command @ ..] = args.as_slice() else {
            return Err(usage().into());
        };
        let manager = DownloadManager::open(directory, ManagerConfig::default()).await?;
        let result = execute(&manager, command).await;
        let shutdown = manager.shutdown().await;
        result?;
        shutdown?;
        Ok(())
    })
}

fn usage() -> io::Error {
    io::Error::other(
        "usage: queue STORE [list | add URL DESTINATION | pause-run ID | resume-run ID]",
    )
}

async fn execute(manager: &DownloadManager, args: &[OsString]) -> Result<(), Box<dyn Error>> {
    match args {
        [command] if command == "list" => {
            for snapshot in manager.list().await? {
                println!(
                    "{} {:?} ({} durable bytes)",
                    snapshot.id.number(),
                    snapshot.state,
                    snapshot.durable_bytes,
                );
            }
        }
        [command, url, path] if command == "add" => {
            let id = manager.add(url.to_str().ok_or_else(usage)?, path).await?;
            println!("Queued {}", id.number());
        }
        [command, id] if command == "pause-run" || command == "resume-run" => {
            let id = id
                .to_str()
                .and_then(|id| id.parse().ok())
                .and_then(DownloadId::from_number)
                .ok_or_else(usage)?;
            if command == "resume-run" {
                manager.resume(id).await?;
            } else {
                manager.start(id).await?;
            }
            eprintln!("Press Enter to pause.");
            tokio::task::spawn_blocking(|| io::stdin().read_line(&mut String::new())).await??;
            let snapshot = match manager.pause(id).await {
                Ok(snapshot) => snapshot,
                Err(ManagerError::TooLate | ManagerError::InvalidState(_)) => {
                    manager.snapshot(id).await?
                }
                Err(error) => return Err(error.into()),
            };
            println!("{snapshot:?}");
        }
        _ => return Err(usage().into()),
    }
    Ok(())
}

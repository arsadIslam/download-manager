use download_manager_core::{DownloadConfig, download};
use std::{env, error::Error, io, time::Duration};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let usage =
        || io::Error::other("usage: download URL DESTINATION [--length BYTES] [--sha256 HEX]");
    let url = args
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(usage)?;
    let path = args.next().ok_or_else(usage)?;
    let mut config = DownloadConfig::default();
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .and_then(|arg| arg.into_string().ok())
            .ok_or_else(usage)?;
        if flag == "--length" {
            config.trusted_length = Some(value.parse()?);
        } else if flag == "--sha256" && value.len() == 64 && value.is_ascii() {
            let mut hash = [0; 32];
            for (index, byte) in hash.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&value[2 * index..2 * index + 2], 16)?;
            }
            config.trusted_sha256 = Some(hash);
        } else {
            return Err(usage().into());
        }
    }
    let mut last = None;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(download(&url, path, &config, |progress| {
        if last.is_none_or(|previous| {
            progress.elapsed.saturating_sub(previous) >= Duration::from_millis(200)
        }) {
            eprintln!(
                "received {} B, written {} B, elapsed {:.2}s",
                progress.received,
                progress.written,
                progress.elapsed.as_secs_f64()
            );
            last = Some(progress.elapsed);
        }
    }))?;
    let seconds = result.elapsed.as_secs_f64();
    let speed = if seconds > 0.0 {
        result.written as f64 / seconds
    } else {
        0.0
    };
    let digest: String = result
        .sha256
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    println!(
        "{} bytes in {:.3}s ({:.0} B/s average)\nSHA-256 {}\nVerification {:?}\nDestination {}",
        result.written,
        seconds,
        speed,
        digest,
        result.verification,
        result.destination.display()
    );
    Ok(())
}

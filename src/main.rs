use std::{
    env,
    io::{self, IsTerminal, Write},
    process::ExitCode,
};

use gkeep::{Client, Snapshot, exchange_token};

fn show_lists(snapshot: &Snapshot) {
    if !snapshot.skipped_nodes().is_empty() {
        eprintln!(
            "Skipped {} undecodable nodes",
            snapshot.skipped_nodes().len()
        );
    }
    for list in snapshot.lists() {
        println!(
            "{}  # {}",
            list.id.escape_debug(),
            list.title.escape_debug()
        );
    }
}

fn prompt(label: &str) -> Result<String, String> {
    let failed = |_| "Input unavailable".to_owned();
    print!("{label}");
    io::stdout().flush().map_err(failed)?;
    let mut line = String::new();
    io::stdin().read_line(&mut line).map_err(failed)?;
    Ok(line.trim().to_owned())
}

async fn run() -> Result<(), String> {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    let command = command.as_deref().and_then(|s| s.to_str());
    if args.next().is_some() || !matches!(command, Some("lists" | "token")) {
        return Err("Usage: gkeep token | lists".into());
    }
    let interactive = command == Some("token");
    let (email, master, device) = if interactive {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err("Terminal required".into());
        }
        let email = prompt("Email: ")?;
        let mut device = prompt("Device ID (blank to generate): ")?;
        if device.is_empty() {
            device = format!("{:016x}", rand::random::<u64>());
        }
        let cookie = rpassword::prompt_password("oauth2_4/... cookie: ")
            .map_err(|_| "Hidden input unavailable")?;
        let master = exchange_token(&email, cookie.trim(), &device)
            .await
            .map_err(|e| e.to_string())?;
        (email, master.as_str().to_owned(), device)
    } else {
        let setting = |name| env::var(name).map_err(|_| format!("Missing {name}"));
        (
            setting("KEEP_EMAIL")?,
            setting("KEEP_MASTER_TOKEN")?,
            setting("KEEP_DEVICE_ID")?,
        )
    };
    if interactive {
        // The cookie works once, so show the new token even if the check below fails.
        println!("KEEP_EMAIL={email}\nKEEP_MASTER_TOKEN={master}\nKEEP_DEVICE_ID={device}");
    }
    let mut client = Client::new(&email, &master, &device).map_err(|e| e.to_string())?;
    let snapshot = client.fetch().await.map_err(|e| e.to_string())?;
    show_lists(&snapshot);
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

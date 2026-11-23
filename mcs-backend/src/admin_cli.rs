use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use mcs_backend::application::{ApplicationConfig, SqliteStore};
use ring::rand::{SecureRandom, SystemRandom};
use std::ffi::OsString;

const USAGE: &str = "Usage: mcs-backend [--init-admin | --reset-admin]\nGenerate administrator credentials in the MCS_DATA_PATH/state/mcs.sqlite3 database and print them once to stdout. No username or password is accepted as input.";

fn random_secret<const N: usize>() -> Result<String, &'static str> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "secure randomness unavailable")?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Called before listener/auth configuration, application startup, or background jobs.
pub(super) async fn handle(args: Vec<OsString>) -> Result<bool, Box<dyn std::error::Error>> {
    let reset = match args.as_slice() {
        [] => return Ok(false),
        [flag] if flag == "--init-admin" => false,
        [flag] if flag == "--reset-admin" => true,
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            return Ok(true);
        }
        _ => return Err(USAGE.into()),
    };
    let store = SqliteStore::open(ApplicationConfig::from_env()?.database_path).await?;
    let password = random_secret::<32>()?;
    let username = if reset {
        let name = store.admin_username().await?;
        store.reset_admin(&name, &password).await?;
        name
    } else {
        let name = format!("admin-{}", random_secret::<12>()?);
        store.init_admin(&name, &password).await?;
        name
    };
    // Not a tracing event: credentials are printed only to this CLI's stdout, after commit.
    println!("Username: {username}\nPassword: {password}");
    Ok(true)
}

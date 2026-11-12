//! Reproduce exact-file acquisition independently; never mutates a job/instance.
use mcs_backend::fetcher::{modrinth::ModrinthArtifactFetcher, types::AcquisitionProgress};
use std::sync::{Arc, Mutex};
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("missing job JSON")?;
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).connect_timeout(std::time::Duration::from_secs(30)).build()?;
    let selected = std::env::args().nth(2).and_then(|s| s.parse::<u64>().ok());
    for requirement in record["snapshot"]["manual_mods"].as_array().ok_or("missing manual requirements")? {
        if selected.is_some_and(|id| requirement["file_id"].as_u64() != Some(id)) { continue }
        let sha1 = requirement["sha1"].as_str().ok_or("missing sha1")?;
        let size = requirement["size"].as_u64().ok_or("missing size")?;
        let messages = Arc::new(Mutex::new(Vec::new())); let copy = messages.clone();
        let progress: AcquisitionProgress = Arc::new(move |message| copy.lock().unwrap().push(message));
        let start = std::time::Instant::now();
        let result = ModrinthArtifactFetcher::fetch_exact_file(&client, "https://api.modrinth.com/v2", "MCS-Backend/0.1.0", sha1, size, 128 * 1024 * 1024, 2 * 1024 * 1024, Some(progress)).await;
        let (success, error) = match result { Ok(Some(_)) => (true, None), Ok(None) => (false, Some("not_found".into())), Err(error) => (false, Some(error.to_string())) };
        println!("{}", serde_json::json!({"file_id":requirement["file_id"],"filename":requirement["filename"],"sha1":sha1,"size":size,"elapsed_ms":start.elapsed().as_millis(),"success":success,"error":error,"progress":messages.lock().unwrap().clone()}));
    }
    Ok(())
}

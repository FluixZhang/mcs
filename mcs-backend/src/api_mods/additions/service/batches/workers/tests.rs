use super::*;

#[test]
fn batch_errors_distinguish_causes_without_persisting_raw_details() {
    for (error, expected) in [
        (FetcherError::HttpStatusError { url: "private-url".into(), status: 403, body: "private-body".into() }, "HTTP 403"),
        (FetcherError::ChecksumMismatch { expected: "private-hash".into(), actual: "private-data".into() }, "文件内容与平台提供的校验值不一致"),
        (FetcherError::HttpError { url: "private-url".into(), message: "private-diagnostic".into() }, "无法从该地址安全地下载文件"),
        (FetcherError::Io(std::io::Error::other("private-path")), "本地暂存"),
    ] {
        let message = acquisition_error(error);
        assert!(message.contains(expected));
        assert!(!message.contains("private"));
    }
}

#[test]
fn cancelled_transfer_preserves_the_file_instead_of_suggesting_a_retry() {
    use serde_json::json;
    let project = json!({"id":"Root", "project_type":"mod"});
    let version = json!({"id":"RootV", "project_id":"Root", "files":[{"primary":true, "filename":"root.jar",
        "url":"https://cdn.modrinth.com/data/Root/versions/RootV/root.jar", "size":12, "hashes":{"sha1":"a".repeat(40)}}]});
    let mut candidate = super::super::candidate::Candidate::parse(PlatformIdentity { provider:Platform::Modrinth,
        project_id:"Root".into(), version_id:"RootV".into() }, &project, &version, "root").unwrap();
    let before = serde_json::to_value(&candidate.file).unwrap();
    assert!(!apply_file_result(&mut candidate, Err("interrupted".into()), false, true));
    assert_eq!(serde_json::to_value(&candidate.file).unwrap(), before);
    assert!(apply_file_result(&mut candidate, Err("unavailable".into()), false, false));
    assert_eq!(candidate.file.state, FileState::AwaitingFile);
    assert_eq!(candidate.file.reason_code.as_deref(), Some("download_unavailable"));
}

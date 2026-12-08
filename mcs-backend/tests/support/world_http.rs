use super::*;
const WORLD: &str = "/api/instances/files-test/world";
const MAP: &str = "minecraft_overworld";

async fn get(f: &Fixture, path: &str) -> Response {
    f.send(f.request("GET", &format!("{WORLD}/{path}"), Value::Null))
        .await
}
async fn document(f: &Fixture, path: &str) -> Value {
    f.check(
        f.request("GET", &format!("{WORLD}/{path}"), Value::Null),
        200,
        true,
    )
    .await
}
#[tokio::test]
async fn modern_disk_registry_tiles_and_revision_work_with_empty_nether() {
    let f = Fixture::new().await;
    let dim = f.dir.join("world/dimensions");
    for path in [
        "minecraft/overworld/region",
        "minecraft/the_nether/data/minecraft",
        "minecraft/the_end/data/minecraft",
        "example/nested/caves/region",
    ] {
        fs::create_dir_all(dim.join(path)).unwrap();
    }
    fs::write(
        dim.join("minecraft/overworld/region/r.-1.0.mca"),
        [0u8; 8192],
    )
    .unwrap();
    let tiles = f.dir.join("squaremap/web/tiles");
    fs::create_dir_all(tiles.join(MAP).join("0")).unwrap();
    fs::write(
        tiles.join("settings.json"),
        json!({"worlds":[{"name":MAP},{"name":"example_nested/caves"}]}).to_string(),
    )
    .unwrap();
    fs::write(
        tiles.join(MAP).join("settings.json"),
        br#"{"zoom":{"max":2},"spawn":{"x":0,"z":0}}"#,
    )
    .unwrap();
    fs::write(tiles.join(MAP).join("markers.json"), b"[]").unwrap();
    fs::write(tiles.join("players.json"), br#"{"players":[]}"#).unwrap();
    assert_eq!(document(&f, "status").await["data_ready"], false);
    fs::write(
        tiles.join(MAP).join("0/-1_0.png"),
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\0\0\0\0\0\0\0\0IEND\0\0\0\0",
    )
    .unwrap();
    let status = document(&f, "status").await;
    assert_eq!(status["runtime_evidence"], "stale");
    assert_eq!(status["squaremap_running"], false);
    assert_eq!(status["data_ready"], true);
    assert_eq!(status["instance_state"], "stopped");
    assert_eq!(status["incomplete"], false);
    let dims = status["dimensions"].as_array().unwrap();
    assert_eq!(dims.len(), 4);
    assert!(dims.iter().any(|d| d["id"] == "minecraft:the_nether"
        && d["disk_path"] == "world/dimensions/minecraft/the_nether"
        && d["map_name"].is_null()));
    assert!(dims
        .iter()
        .any(|d| d["id"] == "example:nested/caves" && d["map_name"] == "example_nested/caves"));
    let r = get(&f, &format!("map/{MAP}/tiles/0/-1/0")).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "image/png");
    assert_eq!(r.headers()["cache-control"], "no-store");
    assert_eq!(document(&f, "map/players").await["players"], json!([]));
    assert_eq!(document(&f, &format!("map/{MAP}/markers")).await, json!([]));
    let query = "dimension=minecraft%3Aoverworld&rx=-1&rz=0";
    let meta = document(&f, &format!("region?{query}")).await;
    let view = f
        .json(
            "GET",
            &format!(
                "/nbt?path={}&expected_revision={}",
                meta["path"].as_str().unwrap(),
                meta["revision"].as_str().unwrap()
            ),
            Value::Null,
            200,
        )
        .await;
    assert_eq!(view["kind"], "region");
    let occ = document(&f, &format!("occupancy?{query}")).await;
    assert_eq!(occ["present"].as_str().unwrap(), "00".repeat(128));
}
#[tokio::test]
async fn related_regions_use_dimension_roots_not_terrain_file_presence() {
    let f = Fixture::new().await;
    for (id, base, storage) in [
        ("minecraft:overworld", "world", "poi"),
        ("minecraft:the_nether", "world/DIM-1", "entities"),
        ("minecraft:the_end", "world/DIM1", "poi"),
        (
            "example:nested/caves",
            "world/dimensions/example/nested/caves",
            "entities",
        ),
    ] {
        let dir = format!("{base}/{storage}");
        let path = format!("{dir}/r.-2.3.mca");
        fs::create_dir_all(f.dir.join(dir)).unwrap();
        fs::write(f.dir.join(&path), [0; 8192]).unwrap();
        let status = document(&f, "status").await;
        assert!(status["dimensions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == id && d["disk_path"] == base));
        let url = format!("region?dimension={id}&rx=-2&rz=3");
        assert_eq!(
            document(&f, &format!("{url}&storage={storage}")).await["path"],
            path
        );
        assert_eq!(get(&f, &url).await.status(), 404);
    }
    let url = "region?dimension=minecraft:overworld&rx=-2&rz=3";
    for invalid in ["", "data", "../poi", "region%2Fpoi"] {
        assert_eq!(
            get(&f, &format!("{url}&storage={invalid}")).await.status(),
            400
        );
    }
    let modern = f.dir.join("world/dimensions/minecraft/overworld");
    fs::create_dir_all(modern.join("data")).unwrap();
    assert_eq!(get(&f, &format!("{url}&storage=poi")).await.status(), 404);
    symlink(f.dir.join("world/poi"), modern.join("poi")).unwrap();
    assert_eq!(get(&f, &format!("{url}&storage=poi")).await.status(), 403);
}

#[tokio::test]
async fn related_inline_chunks_can_be_edited_with_their_own_revision() {
    let f = Fixture::new().await;
    let base = "world/dimensions/example/caves";
    let url = "region?dimension=example:caves&rx=-2&rz=3";
    // Slot 37 is local (5,1); one uncompressed inline compound {v: 7b}.
    let mut bytes = vec![0; 12288];
    bytes[37 * 4..38 * 4].copy_from_slice(&513u32.to_be_bytes());
    bytes[8192..8206].copy_from_slice(&[0, 0, 0, 10, 3, 10, 0, 0, 1, 0, 1, b'v', 7, 0]);
    for storage in ["region", "poi", "entities"] {
        let dir = f.dir.join(base).join(storage);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("r.-2.3.mca"), &bytes).unwrap();
    }
    assert_eq!(
        document(&f, url).await,
        document(&f, &format!("{url}&storage=region")).await
    );
    for storage in ["poi", "entities"] {
        let meta = document(&f, &format!("{url}&storage={storage}")).await;
        let path = meta["path"].as_str().unwrap();
        let revision = meta["revision"].as_str().unwrap();
        let query = format!("nbt?path={path}&expected_revision={revision}");
        let index = document(&f, &query).await;
        let chunk = document(
            &f,
            &format!(
                "{query}&chunk=37&snapshot={}",
                index["snapshot"].as_str().unwrap()
            ),
        )
        .await;
        assert_eq!(chunk["editable"], true);
        assert_eq!(chunk["metadata"]["chunk"]["world_x"], -59);
        let field = &chunk["page"]["children"][0];
        let edit = json!({"path":path,"expected_revision":revision,"snapshot":chunk["snapshot"],"node":field["id"],"value":"42"});
        let mut wrong_file = edit.clone();
        wrong_file["path"] = json!(format!("{base}/region/r.-2.3.mca"));
        assert_eq!(
            f.send(f.request("PUT", &format!("{WORLD}/nbt"), wrong_file))
                .await
                .status(),
            409
        );
        f.busy.store(true, Ordering::SeqCst);
        assert_eq!(
            f.send(f.request("PUT", &format!("{WORLD}/nbt"), edit.clone()))
                .await
                .status(),
            409
        );
        f.busy.store(false, Ordering::SeqCst);
        f.check(
            f.request("PUT", &format!("{WORLD}/nbt"), edit.clone()),
            200,
            true,
        )
        .await;
        assert_eq!(fs::read(f.dir.join(path)).unwrap()[8204], 42);
        assert_eq!(get(&f, &query).await.status(), 409);
        assert_eq!(
            f.send(f.request("PUT", &format!("{WORLD}/nbt"), edit))
                .await
                .status(),
            409
        );
    }
    assert_eq!(
        fs::read(f.dir.join(base).join("region/r.-2.3.mca")).unwrap(),
        bytes
    );
}

#[tokio::test]
async fn occupancy_distinguishes_missing_invalid_and_unreadable() {
    let f = Fixture::new().await;
    let dim = f.dir.join("world/dimensions/example/caves");
    let region = dim.join("region");
    let file = region.join("r.0.0.mca");
    let url = "occupancy?dimension=example%3Acaves&rx=0&rz=0";
    let empty = json!({"present": "00".repeat(128), "invalid": "00".repeat(128)});
    assert_eq!(get(&f, url).await.status(), 404); // unknown dimension
    fs::create_dir_all(dim.join("data")).unwrap();
    assert_eq!(document(&f, url).await, empty); // known dimension, no region directory
    fs::write(&region, b"not a directory").unwrap();
    assert_eq!(get(&f, url).await.status(), 415);
    fs::remove_file(&region).unwrap();
    fs::create_dir(&region).unwrap();
    assert_eq!(document(&f, url).await, empty); // no region file
    fs::write(&file, [0; 8191]).unwrap();
    assert_eq!(get(&f, url).await.status(), 415); // truncated timestamp sector
    let mut bytes = vec![0; 3 * 4096];
    bytes[..8].copy_from_slice(&[0, 0, 2, 1, 0, 0, 3, 1]);
    fs::write(&file, bytes).unwrap();
    assert_eq!(document(&f, url).await, json!({
        "present": format!("01{}", "00".repeat(127)),
        "invalid": format!("02{}", "00".repeat(127)),
    }));
    fs::remove_file(&file).unwrap();
    symlink("nonexistent", file).unwrap();
    assert_eq!(get(&f, url).await.status(), 403); // dangling link is not absence
}

#[tokio::test]
async fn regions_index_and_batch_occupancy_cover_valid_missing_and_corrupt_files() {
    let f = Fixture::new().await;
    let dim = f.dir.join("world/dimensions/example/caves");
    let region = dim.join("region");
    assert_eq!(
        get(&f, "regions?dimension=example%3Acaves").await.status(),
        404
    );
    fs::create_dir_all(dim.join("data")).unwrap();
    assert_eq!(
        document(&f, "regions?dimension=example%3Acaves").await,
        json!({ "regions": [], "truncated": false })
    );
    assert_eq!(
        document(
            &f,
            "occupancy/batch?dimension=example%3Acaves&coords=0,0;1,-1"
        )
        .await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    fs::create_dir(&region).unwrap();
    let mut valid = vec![0; 3 * 4096];
    valid[..8].copy_from_slice(&[0, 0, 2, 1, 0, 0, 3, 1]);
    fs::write(region.join("r.0.0.mca"), valid).unwrap();
    fs::write(region.join("r.-1.2.mca"), [0; 128]).unwrap(); // truncated
    fs::write(region.join("r.01.0.mca"), [0; 8192]).unwrap(); // non-canonical
    symlink("nonexistent", region.join("r.2.0.mca")).unwrap(); // symlink

    assert_eq!(
        document(&f, "regions?dimension=example%3Acaves").await,
        json!({ "regions": [[0, 0], [2, 0], [-1, 2]], "truncated": false })
    );

    let batch = document(
        &f,
        "occupancy/batch?dimension=example%3Acaves&coords=0,0;-1,2;2,0;5,5;0,0",
    )
    .await;
    let items = batch["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert_eq!(items[0]["rx"], 0);
    assert_eq!(items[0]["rz"], 0);
    assert_eq!(items[0]["status"], "ok");
    assert_eq!(
        items[0]["present"],
        format!("01{}", "00".repeat(127))
    );
    assert_eq!(
        items[0]["invalid"],
        format!("02{}", "00".repeat(127))
    );
    assert_eq!(items[1]["status"], "error");
    assert_eq!(items[2]["status"], "error");
    assert_eq!(items[3]["status"], "ok");
    assert_eq!(items[3]["present"], "00".repeat(128));

    // Reject empty, malformed, out-of-bounds, and oversized batches.
    let too_many = (0..65)
        .map(|i| format!("{i},0"))
        .collect::<Vec<_>>()
        .join(";");
    for bad in [
        "occupancy/batch?dimension=example%3Acaves&coords=",
        "occupancy/batch?dimension=example%3Acaves&coords=abc",
        "occupancy/batch?dimension=example%3Acaves&coords=99999,0",
        &format!("occupancy/batch?dimension=example%3Acaves&coords={too_many}"),
    ] {
        assert_eq!(get(&f, bad).await.status(), 400, "{bad}");
    }
}

#[tokio::test]
async fn world_http_does_not_proxy_arbitrary_paths_or_linked_artifacts() {
    let f = Fixture::new().await;
    let tiles = f.dir.join("squaremap/web/tiles");
    fs::create_dir_all(tiles.join(MAP)).unwrap();
    fs::write(
        tiles.join("settings.json"),
        json!({"worlds":[{"name":MAP}]}).to_string(),
    )
    .unwrap();
    fs::write(f.dir.join("private.json"), br#"{"secret":true}"#).unwrap();
    symlink(
        f.dir.join("private.json"),
        tiles.join(MAP).join("settings.json"),
    )
    .unwrap();
    for (suffix, status) in [
        (format!("map/{MAP}/settings"), 403),
        (format!("map/{MAP}/settings.json"), 404),
        ("map/unlisted/markers".into(), 404),
        ("map/%2e%2e%2fsecret/markers".into(), 400),
        ("map/index.html".into(), 404),
        ("region?dimension=minecraft%3A..%2F..&rx=0&rz=0".into(), 400),
        (
            "occupancy?dimension=minecraft%3Aoverworld&rx=-2147483648&rz=0".into(),
            400,
        ),
    ] {
        assert_eq!(get(&f, &suffix).await.status(), status, "{suffix}");
    }
    let mut req = f.request("GET", &format!("{WORLD}/status"), Value::Null);
    req.headers_mut().remove("cookie");
    assert_eq!(f.send(req).await.status(), 401);
    let mut req = f.request("GET", &format!("{WORLD}/map/players"), Value::Null);
    req.headers_mut()
        .insert("cookie", "mcs_session=reader".parse().unwrap());
    assert_eq!(f.send(req).await.status(), 403);
    assert_eq!(
        f.send(f.request(
            "GET",
            "/api/instances/unregistered/world/map/settings",
            Value::Null
        ))
        .await
        .status(),
        404
    );
    assert_eq!(
        f.send(f.request("POST", &format!("{WORLD}/status"), Value::Null))
            .await
            .status(),
        405
    );
    fs::write(tiles.join("players.json"), vec![0; 1024 * 1024 + 1]).unwrap();
    assert_eq!(get(&f, "map/players").await.status(), 413);
    fs::remove_file(tiles.join("settings.json")).unwrap();
    fs::hard_link(f.dir.join("private.json"), tiles.join("settings.json")).unwrap();
    assert_eq!(get(&f, "map/settings").await.status(), 403);
    fs::rename(f.dir.join("squaremap"), f.dir.join("old")).unwrap();
    symlink(f.dir.join("old"), f.dir.join("squaremap")).unwrap();
    assert!(!get(&f, "map/settings").await.status().is_success());
}

#[tokio::test]
async fn render_chunk_requires_live_instance_and_rejects_command_fields() {
    let f = Fixture::new().await;
    let path = format!("{WORLD}/render-chunk");
    let mut body = json!({"dimension":"minecraft:overworld", "cx":-1,"cz":2});
    let mut cross_origin = f.request("POST", &path, body.clone());
    cross_origin.headers_mut().remove("origin");
    assert_eq!(f.send(cross_origin).await.status(), 403);
    f.check(f.request("POST", &path, body.clone()), 409, true).await;
    body["command"] = json!("list");
    assert_eq!(f.send(f.request("POST", &path, body)).await.status(), 422);
}

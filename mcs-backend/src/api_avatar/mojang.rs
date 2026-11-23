use super::{Avatar, Failure, PIXELS};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::io::Cursor;

// Never forward arbitrary profile URLs, even from the session server. Legacy
// profiles use http, but only the validated hash enters the fixed HTTPS URL.
fn texture_hash(url: &str) -> Option<&str> {
    let h = url
        .strip_prefix("https://textures.minecraft.net/texture/")
        .or_else(|| url.strip_prefix("http://textures.minecraft.net/texture/"))?;
    ((32..=64).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_hexdigit())).then_some(h)
}
fn profile(body: &[u8], id: &str) -> Result<String, Failure> {
    let p: Value = serde_json::from_slice(body).map_err(|_| Failure::Unavailable)?;
    if p["id"].as_str().and_then(super::uuid).as_deref() != Some(id) {
        return Err(Failure::Unavailable);
    }
    let props = p["properties"].as_array().ok_or(Failure::Unavailable)?;
    let prop = props
        .iter()
        .find(|v| v["name"] == "textures")
        .ok_or(Failure::Missing)?;
    let data = STANDARD
        .decode(prop["value"].as_str().ok_or(Failure::Unavailable)?)
        .map_err(|_| Failure::Unavailable)?;
    let t: Value = serde_json::from_slice(&data).map_err(|_| Failure::Unavailable)?;
    let skin = t.pointer("/textures/SKIN").ok_or(Failure::Missing)?;
    texture_hash(skin["url"].as_str().ok_or(Failure::Unavailable)?)
        .map(str::to_string)
        .ok_or(Failure::Unavailable)
}
async fn body(client: &Client, url: &str, mime: &str, max: usize) -> Result<Vec<u8>, Failure> {
    let mut res = client
        .get(url)
        .send()
        .await
        .map_err(|_| Failure::Unavailable)?;
    match res.status() {
        StatusCode::OK => (),
        StatusCode::NOT_FOUND | StatusCode::NO_CONTENT => return Err(Failure::Missing),
        _ => return Err(Failure::Unavailable),
    }
    let content_type = res
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if !content_type.eq_ignore_ascii_case(mime)
        || res.content_length().is_some_and(|v| v > max as u64)
    {
        return Err(Failure::Unavailable);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| Failure::Unavailable)? {
        if chunk.len() > max - bytes.len() {
            return Err(Failure::Unavailable);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
pub(super) async fn fetch(client: &Client, id: &str) -> Avatar {
    let json = body(
        client,
        &format!("https://sessionserver.mojang.com/session/minecraft/profile/{id}"),
        "application/json",
        32 * 1024,
    )
    .await?;
    let hash = profile(&json, id)?;
    let skin = body(
        client,
        &format!("https://textures.minecraft.net/texture/{hash}"),
        "image/png",
        128 * 1024,
    )
    .await?;
    face(&skin).ok_or(Failure::Unavailable)
}
fn face(bytes: &[u8]) -> Option<[u8; PIXELS]> {
    let mut dec =
        png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: 512 * 1024 });
    dec.set_transformations(png::Transformations::normalize_to_color8());
    dec.set_ignore_iccp_chunk(true);
    dec.set_ignore_text_chunk(true);
    let mut reader = dec.read_info().ok()?;
    let info = reader.info();
    if info.width != 64 || !matches!(info.height, 32 | 64) || info.animation_control.is_some() {
        return None;
    }
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let out = reader.next_frame(&mut pixels).ok()?;
    reader.finish().ok()?;
    let n = out.color_type.samples();
    let pixel = |x, y| {
        let i: usize = (64 * y + x) * n;
        let p = &pixels[i..i + n];
        match p {
            &[r, g, b, a] => [r, g, b, a],
            &[r, g, b] => [r, g, b, 255],
            &[g, a] => [g, g, g, a],
            &[g] => [g, g, g, 255],
            _ => unreachable!(),
        }
    };
    let mut rgb = [0; PIXELS];
    // Old 64x32 skins with a fully opaque outer layer use Minecraft's legacy
    // convention: the solid unused hat area is not an opaque black helmet.
    let blank_hat = out.height == 32 && (0..32).all(|y| (32..64).all(|x| pixel(x, y)[3] >= 128));
    for y in 0..8 {
        for x in 0..8 {
            let base = pixel(8 + x, 8 + y);
            let hat = pixel(40 + x, 8 + y);
            let a = if blank_hat { 0 } else { u32::from(hat[3]) };
            for c in 0..3 {
                rgb[(y * 8 + x) * 3 + c] =
                    ((u32::from(base[c]) * (255 - a) + u32::from(hat[c]) * a + 127) / 255) as u8;
            }
        }
    }
    Some(rgb)
}
pub(super) fn encode(rgb: &[u8; PIXELS]) -> Result<Vec<u8>, png::EncodingError> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 8, 8);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(rgb)?;
    }
    Ok(bytes)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_only_accepts_official_hash_for_requested_uuid() {
        let hash = "a".repeat(64);
        let id = "0".repeat(32);
        let data = serde_json::json!({"textures":{"SKIN":{"url":format!("http://textures.minecraft.net/texture/{hash}")}}});
        let json=serde_json::json!({"id":id,"properties":[{"name":"textures","value":STANDARD.encode(data.to_string())}]}).to_string();
        assert_eq!(profile(json.as_bytes(), &id), Ok(hash.clone()));
        assert!(profile(json.as_bytes(), &"1".repeat(32)).is_err());
        for url in [
            format!("https://textures.minecraft.net.evil.test/texture/{hash}"),
            format!("https://textures.minecraft.net/texture/{hash}?x"),
            "file:///dev/null".into(),
            "https://textures.minecraft.net/texture/../x".into(),
        ] {
            assert!(texture_hash(&url).is_none())
        }
    }
    #[test]
    fn crops_and_composites_real_png_only() {
        for h in [32, 64] {
            let mut skin = vec![0; 64 * h * 4];
            skin[(64 * 8 + 8) * 4..][..4].copy_from_slice(&[255, 0, 0, 255]);
            skin[(64 * 8 + 40) * 4..][..4].copy_from_slice(&[0, 0, 255, 128]);
            let mut b = vec![];
            {
                let mut enc = png::Encoder::new(&mut b, 64, h as u32);
                enc.set_color(png::ColorType::Rgba);
                enc.write_header().unwrap().write_image_data(&skin).unwrap()
            }
            let Some(p) = face(&b) else { panic!() };
            assert_eq!(p[..3], [127, 0, 128]);
            assert_eq!(&encode(&p).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
        }
        assert!(face(&encode(&[0; PIXELS]).unwrap()).is_none());
        assert!(face(b"\x89PNG\r\n\x1a\nnot a skin").is_none());
    }

    #[tokio::test]
    async fn rejects_chunked_oversize_wrong_type_and_redirect_responses() {
        use axum::{
            body::{Body, Bytes},
            response::Redirect,
            routing::get,
            Router,
        };
        let server = Router::new()
            .route(
                "/stream",
                get(|| async {
                    let stream = futures_util::stream::iter([
                        Ok::<_, std::io::Error>(Bytes::from_static(b"123")),
                        Ok(Bytes::from_static(b"456")),
                    ]);
                    ([("content-type", "image/png")], Body::from_stream(stream))
                }),
            )
            .route("/text", get(|| async { "not a png" }))
            .route(
                "/redirect",
                get(|| async { Redirect::temporary("/stream") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for (path, limit) in [("stream", 4), ("text", 100), ("redirect", 100)] {
            assert_eq!(
                body(&client, &format!("{base}/{path}"), "image/png", limit).await,
                Err(Failure::Unavailable)
            );
        }
        assert_eq!(
            body(&client, &format!("{base}/stream"), "image/png", 6)
                .await
                .unwrap(),
            b"123456"
        );
        task.abort();
    }
}

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{DefaultBodyLimit, Multipart},
    http::{Request, StatusCode},
    routing::post,
};
use futures::StreamExt;
use tower::ServiceExt;

#[tokio::test]
async fn chunked_uploads_preserve_fields_and_reject_incomplete_or_oversize_bodies() {
    let app = Router::new()
        .route(
            "/upload",
            post(|mut multipart: Multipart| async move {
                let mut fields = Vec::new();
                while let Some(field) = multipart
                    .next_field()
                    .await
                    .map_err(|_| StatusCode::BAD_REQUEST)?
                {
                    let name = field.name().unwrap_or_default().to_string();
                    let bytes = field.bytes().await.map_err(|_| StatusCode::BAD_REQUEST)?;
                    fields.push((name, bytes.to_vec()));
                }
                Ok::<_, StatusCode>(axum::Json(fields))
            }),
        )
        .layer(DefaultBodyLimit::max(512));
    let valid = b"--boundary\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nhello\r\n--boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n\0\xff\r\n--boundary--\r\n";
    let mut oversized = valid.to_vec();
    let text_start = valid
        .windows(5)
        .position(|bytes| bytes == b"hello")
        .unwrap();
    oversized.splice(text_start..text_start + 5, std::iter::repeat_n(b'x', 512));
    for (bytes, expected) in [
        (valid.to_vec(), StatusCode::OK),
        (valid[..valid.len() - 20].to_vec(), StatusCode::BAD_REQUEST),
        (oversized, StatusCode::BAD_REQUEST),
    ] {
        let chunks: Vec<_> = bytes
            .chunks(3)
            .map(|chunk| Ok::<_, std::io::Error>(Bytes::copy_from_slice(chunk)))
            .collect();
        let request = Request::post("/upload")
            .header("content-type", "multipart/form-data; boundary=boundary")
            .body(Body::from_stream(futures::stream::iter(chunks).then(
                |chunk| async {
                    tokio::task::yield_now().await;
                    chunk
                },
            )))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            let body = to_bytes(response.into_body(), 512).await.unwrap();
            let fields: Vec<(String, Vec<u8>)> = serde_json::from_slice(&body).unwrap();
            assert_eq!(
                fields,
                vec![
                    ("text".into(), b"hello".to_vec()),
                    ("file".into(), vec![0, 255])
                ]
            );
        }
    }
}

use super::Viewer;
use crate::protocol::ComputerUseErrorCode;
use crate::protocol::DesktopEnvironment;
use pretty_assertions::assert_eq;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

async fn get(address: &str, host: &str, path: &str, extra_headers: &str) -> String {
    let mut stream = TcpStream::connect(address)
        .await
        .expect("connect to viewer");
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{extra_headers}\r\n");
    stream.write_all(request.as_bytes()).await.expect("request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .await
        .expect("response");
    response
}

#[tokio::test]
async fn viewer_is_local_session_scoped_and_does_not_arm_a_future_browser() {
    let environment = DesktopEnvironment::new(":97", "not used by the viewer");
    let mut viewer = Viewer::open(&environment, [0; 16]).await.expect("open");
    let status = viewer.status().await;
    assert!(!status.connected);
    assert!(!status.human_control);
    let err = viewer
        .set_human_control(true)
        .await
        .expect_err("no browser");
    assert_eq!(err.code, ComputerUseErrorCode::ViewerNotConnected);
    let page = &viewer.page;
    let address = &page.host;
    assert!(address.starts_with("127.0.0.1:"));
    assert_eq!(status.url, format!("http://{address}{}", page.path));

    let response = get(address, address, &page.path, "").await;
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.contains("cache-control: no-store"));
    assert!(response.contains("frame-ancestors 'none'"));
    assert!(
        get(address, address, "/", "")
            .await
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        get(address, "not-local.example", &page.path, "")
            .await
            .starts_with("HTTP/1.1 404")
    );
    let socket = format!("{}socket", page.path);
    let rejected = get(
        address,
        address,
        &socket,
        "Origin: https://another.example\r\n",
    )
    .await;
    assert!(rejected.starts_with("HTTP/1.1 403"));

    let old_host = page.host.clone();
    viewer.close().await;
    assert!(TcpStream::connect(&old_host).await.is_err());
    let mut replacement = Viewer::open(&environment, [1; 16]).await.expect("restart");
    assert_ne!(replacement.page.path, viewer.page.path);
    assert!(
        get(
            &replacement.page.host,
            &replacement.page.host,
            &viewer.page.path,
            ""
        )
        .await
        .starts_with("HTTP/1.1 404")
    );
    replacement.close().await;
}

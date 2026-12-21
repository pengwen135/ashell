//! No AppKit window is created by these tests.
use super::*;

#[test]
fn macos_reject_partial_visibility_and_nonfinite_clip() {
    use native::macos::contained;
    let area = [1., 3., 250., 210.];
    assert!(contained(area, area));
    assert!(contained(area, [0., 0., 251., 213.]));
    assert!(!contained(area, [0., 0., 250.5, 213.]));
    assert!(!contained(area, [1., 3.5, 250., 210.]));
    assert!(!contained(area, [0., 0., f64::NAN, 213.]));
}

#[tokio::test]
async fn macos_no_registered_webview_no_capability() {
    assert_eq!(native::macos::BACKEND, "Metal");
    assert!(!native::available().await);
    let _: fn(&tauri::WebviewWindow) = native::register;
    let _: fn(&str, &tauri::WindowEvent) = native::window_event;
    fn send<T: Send + 'static>() {}
    send::<rdp_renderer::BoundSurface>();
    send::<shared::UnixFrames>();
}

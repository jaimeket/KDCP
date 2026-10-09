//! macOS shell integration behind `cfg`, so other platforms keep building (plan §6).

/// Sets the Dock icon's badge (`None` clears it). Must run on the main thread; elsewhere it
/// does nothing.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // AppKit calls (objc2 marks them unsafe); main thread is checked below
pub fn set_dock_badge(label: Option<&str>) {
    use objc2::rc::Retained;
    use objc2_app_kit::NSApplication;
    use objc2_foundation::{MainThreadMarker, NSString};
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let label: Option<Retained<NSString>> = label.map(NSString::from_str);
    // SAFETY: on the main thread (`mtm`), with a valid NSString or nil.
    unsafe { app.dockTile().setBadgeLabel(label.as_deref()) };
}

#[cfg(not(target_os = "macos"))]
pub fn set_dock_badge(_label: Option<&str>) {}

/// The badge text for `n` unfinished jobs.
pub fn badge_text(n: usize) -> Option<String> {
    (n > 0).then(|| n.to_string())
}

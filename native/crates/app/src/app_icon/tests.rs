use super::*;

const SOURCE: &[u8] = include_bytes!("../../../../../port/AppIcon.png");

#[test]
fn window_icon_is_the_desktop_files_picture_at_256_px() {
    let icon = window_icon_image(SOURCE);
    assert_eq!(icon.dimensions(), (WINDOW_ICON_SIZE, WINDOW_ICON_SIZE));
    // Same picture: the scaled icon's mean color is the 512 px source's, within rounding of the filter.
    let source = image::load_from_memory_with_format(SOURCE, image::ImageFormat::Png).unwrap().to_rgba8();
    let mean = |image: &image::RgbaImage| {
        let mut sum = [0u64; 4];
        for pixel in image.pixels() {
            for (total, channel) in sum.iter_mut().zip(pixel.0) {
                *total += u64::from(channel);
            }
        }
        sum.map(|total| total / u64::from(image.width() * image.height()))
    };
    let (scaled, original) = (mean(&icon), mean(&source));
    for (scaled, original) in scaled.into_iter().zip(original) {
        assert!(scaled.abs_diff(original) <= 2, "mean RGBA {scaled:?} vs source {original:?}");
    }
    // An app icon: real artwork, not an empty property. The mark is four diamonds, so the middle pixel is canvas —
    // the opaque share of the picture is what proves the icon.
    let opaque = icon.pixels().filter(|pixel| pixel.0[3] == 255).count();
    let share = opaque as f64 / f64::from(WINDOW_ICON_SIZE * WINDOW_ICON_SIZE);
    assert!(share > 0.2, "opaque share {share:.2}");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_windows_carry_the_icon_and_share_one_decode() {
    let first = window_icon().expect("Linux windows set _NET_WM_ICON");
    let second = window_icon().unwrap();
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert_eq!(first.dimensions(), (WINDOW_ICON_SIZE, WINDOW_ICON_SIZE));
}

#[test]
fn on_wslg_wayland_the_app_id_is_the_key_wslg_gives_the_desktop_file() {
    let name = crate::product::linux_desktop_name().expect("port/product.json names the desktop file");
    assert_eq!(app_id(Some(name.clone()), true).as_deref(), Some("factory"));
    // Elsewhere (X11's WM_CLASS, other compositors) the app id stays the desktop file's name, its StartupWMClass.
    assert_eq!(app_id(Some(name.clone()), false), Some(name));
    // Names WSLg keys whole stay whole.
    for whole in ["rscode", ".rscode", "rscode."] {
        assert_eq!(app_id(Some(whole.into()), true).as_deref(), Some(whole));
    }
    assert_eq!(app_id(None, true), None);
}

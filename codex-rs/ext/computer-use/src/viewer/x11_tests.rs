use image::Rgb;
use image::RgbImage;
use pretty_assertions::assert_eq;
use x11rb::protocol::xfixes::GetCursorImageReply;

use super::Input;
use super::keyboard::Keyboard;
use super::overlay_cursor;

#[test]
fn semantic_keys_use_desktop_shift_levels_and_keep_navigation_modifiers() {
    let keyboard = Keyboard::from_mapping(
        40,
        2,
        &[
            0xffe1, 0, // Shift
            0xffe3, 0, // Control
            0x61, 0x41, // a, A
            0x32, 0x40, // 2, @
            0xff09, 0xfe20, // Tab, ISO Left Tab
            0xff0d, 0, // Return
        ],
    );
    let chord = |key, ctrl, shift| keyboard.chord(key, ctrl, false, shift, false);
    assert_eq!(chord("A", false, false), Some(vec![40, 42]));
    assert_eq!(chord("a", true, false), Some(vec![41, 42]));
    assert_eq!(chord("@", false, false), Some(vec![40, 43]));
    assert_eq!(chord("2", false, true), Some(vec![43]));
    assert_eq!(chord("Tab", false, true), Some(vec![40, 44]));
    assert_eq!(chord("Enter", false, false), Some(vec![45]));
    assert_eq!(chord("Dead", false, false), None);
    assert_eq!(chord("!", false, true), None);
    assert_eq!(keyboard.chord("a", false, true, false, false), None);
}

#[test]
fn pointer_events_require_in_bounds_coordinates_buttons_and_wheel_steps() {
    assert!(Input::Move { x: 1439, y: 899 }.validate().is_ok());
    for event in [
        Input::Move { x: 1440, y: 0 },
        Input::Move { x: 0, y: -1 },
        Input::Button {
            x: -1,
            y: 1,
            button: 0,
            down: true,
        },
        Input::Button {
            x: 0,
            y: 0,
            button: 3,
            down: false,
        },
        Input::Wheel {
            x: 0,
            y: 900,
            dx: 0,
            dy: 1,
        },
        Input::Wheel {
            x: 0,
            y: 0,
            dx: -2,
            dy: 0,
        },
    ] {
        assert!(event.validate().is_err());
    }
    assert!(serde_json::from_str::<Input>(r#"{"type":"release","x":0}"#).is_err());
}

#[test]
fn cursor_hotspot_clips_and_blends_premultiplied_argb() {
    let mut frame = RgbImage::from_pixel(2, 1, Rgb([0, 0, 255]));
    overlay_cursor(
        &mut frame,
        &GetCursorImageReply {
            xhot: 1,
            yhot: 1,
            width: 4,
            height: 2,
            cursor_image: vec![
                0xffffffff, 0xffffffff, 0xffffffff, 0xffffffff, 0xffffffff, 0x80800000, 0,
                0xffffffff,
            ],
            ..Default::default()
        },
    );
    assert_eq!(frame.as_raw(), &[128, 0, 127, 0, 0, 255]);
}

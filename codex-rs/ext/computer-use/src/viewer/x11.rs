use std::sync::Arc;

use anyhow::Result;
use anyhow::ensure;
use image::RgbImage;
use image::codecs::jpeg::JpegEncoder;
use serde::Deserialize;
use x11rb::connection::Connection;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xfixes::GetCursorImageReply;
use x11rb::protocol::xproto;
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::reexports::x11rb_protocol::parse_display::ConnectAddress;
use x11rb::rust_connection::DefaultStream;
use x11rb::rust_connection::RustConnection;

use crate::protocol::SCREENSHOT_VIEWPORT_DEPTH;
use crate::protocol::SCREENSHOT_VIEWPORT_HEIGHT;
use crate::protocol::SCREENSHOT_VIEWPORT_WIDTH;

mod keyboard;

pub(super) struct Desktop {
    connection: Arc<RustConnection>,
}

pub(super) struct Controls {
    connection: Arc<RustConnection>,
    keyboard: keyboard::Keyboard,
    held_buttons: [bool; 7],
    held_keys: Vec<u8>,
}

pub(super) fn connect(display: &str, cookie: [u8; 16]) -> Result<(Desktop, Controls)> {
    let number: u16 = display
        .strip_prefix(':')
        .ok_or_else(|| anyhow::anyhow!("invalid private display"))?
        .parse()?;
    let address = ConnectAddress::Socket(format!("/tmp/.X11-unix/X{number}"));
    let (stream, _) = DefaultStream::connect(&address)?;
    let connection = Arc::new(RustConnection::connect_to_stream_with_auth_info(
        stream,
        0,
        b"MIT-MAGIC-COOKIE-1".to_vec(),
        cookie.to_vec(),
    )?);
    validate_screen(connection.setup())?;
    ensure!(
        connection
            .xfixes_query_version(2, 0)?
            .reply()?
            .major_version
            >= 2,
        "XFixes cursor capture unavailable"
    );
    ensure!(
        connection.xtest_get_version(2, 2)?.reply()?.major_version == 2,
        "XTEST input unavailable"
    );
    let keyboard = keyboard::Keyboard::load(&connection)?;
    Ok((
        Desktop {
            connection: Arc::clone(&connection),
        },
        Controls {
            connection,
            keyboard,
            held_buttons: [false; 7],
            held_keys: Vec::new(),
        },
    ))
}

fn validate_screen(setup: &xproto::Setup) -> Result<()> {
    let screen = &setup.roots[0];
    ensure!(
        u32::from(screen.width_in_pixels) == SCREENSHOT_VIEWPORT_WIDTH
            && u32::from(screen.height_in_pixels) == SCREENSHOT_VIEWPORT_HEIGHT
            && screen.root_depth == SCREENSHOT_VIEWPORT_DEPTH,
        "unexpected private display geometry"
    );
    ensure!(
        setup.image_byte_order == xproto::ImageOrder::LSB_FIRST
            && setup.pixmap_formats.iter().any(|format| {
                format.depth == screen.root_depth
                    && format.bits_per_pixel == 32
                    && format.scanline_pad == 32
            })
            && screen
                .allowed_depths
                .iter()
                .flat_map(|depth| &depth.visuals)
                .any(|visual| {
                    visual.visual_id == screen.root_visual
                        && visual.class == xproto::VisualClass::TRUE_COLOR
                        && visual.red_mask == 0xff0000
                        && visual.green_mask == 0x00ff00
                        && visual.blue_mask == 0x0000ff
                }),
        "unsupported private display pixel format"
    );
    Ok(())
}

impl Desktop {
    pub(super) fn frame(&self) -> Result<Vec<u8>> {
        let screen = &self.connection.setup().roots[0];
        let image = self.connection.get_image(
            xproto::ImageFormat::Z_PIXMAP,
            screen.root,
            0,
            0,
            screen.width_in_pixels,
            screen.height_in_pixels,
            u32::MAX,
        )?;
        let cursor = self.connection.xfixes_get_cursor_image()?;
        let image = image.reply()?;
        ensure!(
            image.depth == screen.root_depth
                && image.visual == screen.root_visual
                && image.data.len()
                    == usize::from(screen.width_in_pixels)
                        * usize::from(screen.height_in_pixels)
                        * 4,
            "unexpected private display frame"
        );
        let mut rgb = RgbImage::new(SCREENSHOT_VIEWPORT_WIDTH, SCREENSHOT_VIEWPORT_HEIGHT);
        for (pixel, bgrx) in rgb.pixels_mut().zip(image.data.chunks_exact(4)) {
            pixel.0 = [bgrx[2], bgrx[1], bgrx[0]];
        }
        overlay_cursor(&mut rgb, &cursor.reply()?);
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 82).encode_image(&rgb)?;
        Ok(jpeg)
    }
}

fn overlay_cursor(image: &mut RgbImage, cursor: &GetCursorImageReply) {
    if cursor.width == 0 {
        return;
    }
    let left = i32::from(cursor.x) - i32::from(cursor.xhot);
    let top = i32::from(cursor.y) - i32::from(cursor.yhot);
    for (y, row) in cursor
        .cursor_image
        .chunks_exact(usize::from(cursor.width))
        .enumerate()
    {
        for (x, argb) in row.iter().enumerate() {
            let x = left + x as i32;
            let y = top + y as i32;
            if x < 0 || y < 0 {
                continue;
            }
            let Some(pixel) = image.get_pixel_mut_checked(x as u32, y as u32) else {
                continue;
            };
            // XFixes returns premultiplied ARGB, so only the background needs scaling.
            let [alpha, red, green, blue] = argb.to_be_bytes();
            for (channel, foreground) in pixel.0.iter_mut().zip([red, green, blue]) {
                let background = u16::from(*channel) * u16::from(255 - alpha) / 255;
                *channel = foreground.saturating_add(background as u8);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Input {
    Move {
        x: i16,
        y: i16,
    },
    Button {
        x: i16,
        y: i16,
        button: u8,
        down: bool,
    },
    Wheel {
        x: i16,
        y: i16,
        dx: i8,
        dy: i8,
    },
    Key {
        key: String,
        ctrl: bool,
        alt: bool,
        shift: bool,
        meta: bool,
    },
    Release {},
}

impl Input {
    fn validate(&self) -> Result<()> {
        let (x, y) = match *self {
            Self::Move { x, y } => (x, y),
            Self::Button { x, y, button, .. } => {
                ensure!(button <= 2, "invalid pointer button");
                (x, y)
            }
            Self::Wheel { x, y, dx, dy } => {
                ensure!(
                    (-1..=1).contains(&dx) && (-1..=1).contains(&dy),
                    "invalid wheel direction"
                );
                (x, y)
            }
            Self::Key { .. } | Self::Release {} => return Ok(()),
        };
        ensure!(
            (0..SCREENSHOT_VIEWPORT_WIDTH as i16).contains(&x)
                && (0..SCREENSHOT_VIEWPORT_HEIGHT as i16).contains(&y),
            "invalid pointer position"
        );
        Ok(())
    }
}

impl Controls {
    pub(super) fn input(&mut self, event: Input) -> Result<bool> {
        event.validate()?;
        match event {
            Input::Move { x, y } => self.move_to(x, y)?,
            Input::Button { x, y, button, down } => {
                self.move_to(x, y)?;
                self.button(button + 1, down)?;
            }
            Input::Wheel { x, y, dx, dy } => {
                self.move_to(x, y)?;
                for (delta, negative, positive) in [(dy, 4, 5), (dx, 6, 7)] {
                    if delta != 0 {
                        let button = if delta < 0 { negative } else { positive };
                        self.button(button, true)?;
                        self.button(button, false)?;
                    }
                }
            }
            Input::Key {
                key,
                ctrl,
                alt,
                shift,
                meta,
            } => {
                let Some(chord) = self.keyboard.chord(&key, ctrl, alt, shift, meta) else {
                    return Ok(false);
                };
                for code in chord {
                    self.held_keys.push(code);
                    self.fake_input(xproto::KEY_PRESS_EVENT, code, 0, 0)?;
                }
                self.release_keys()?;
            }
            Input::Release {} => self.release()?,
        }
        Ok(true)
    }

    fn move_to(&self, x: i16, y: i16) -> Result<()> {
        self.fake_input(xproto::MOTION_NOTIFY_EVENT, 0, x, y)
    }

    fn fake_input(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        let root = self.connection.setup().roots[0].root;
        self.connection
            .xtest_fake_input(kind, detail, 0, root, x, y, 0)?
            .check()?;
        Ok(())
    }

    fn button(&mut self, button: u8, down: bool) -> Result<()> {
        let index = usize::from(button - 1);
        if self.held_buttons[index] != down {
            self.held_buttons[index] = true;
            let kind = if down {
                xproto::BUTTON_PRESS_EVENT
            } else {
                xproto::BUTTON_RELEASE_EVENT
            };
            self.fake_input(kind, button, 0, 0)?;
            self.held_buttons[index] = down;
        }
        Ok(())
    }

    fn release_keys(&mut self) -> Result<()> {
        let mut result = Ok(());
        for index in (0..self.held_keys.len()).rev() {
            match self.fake_input(xproto::KEY_RELEASE_EVENT, self.held_keys[index], 0, 0) {
                Ok(()) => {
                    self.held_keys.remove(index);
                }
                Err(error) => result = Err(error),
            }
        }
        result
    }

    pub(super) fn release(&mut self) -> Result<()> {
        let mut result = self.release_keys();
        for button in 1..=7 {
            result = result.and(self.button(button, false));
        }
        result
    }
}

#[cfg(test)]
#[path = "x11_tests.rs"]
mod tests;

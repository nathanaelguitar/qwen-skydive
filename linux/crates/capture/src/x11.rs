//! X11 plumbing: connection, primary-output geometry (RandR) and root-window GetImage.
use crate::pure::{pick_primary, MonitorLite};
use anyhow::{anyhow, bail, Result};
use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat};
use x11rb::rust_connection::RustConnection;

/// Identity and geometry of the main (primary) display, in root-window pixels.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DisplayInfo {
    /// RandR output id of the primary monitor (0 when RandR is unavailable).
    pub id: u32,
    /// Left edge in root coordinates.
    pub x: i32,
    /// Top edge in root coordinates.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// An open X connection with the facts capture needs.
pub struct Conn {
    conn: RustConnection,
    root: u32,
    root_w: u32,
    root_h: u32,
    randr15: bool,
}

impl Conn {
    /// Connects to `$DISPLAY` and verifies the root window is 32 bits per pixel little-endian.
    pub fn open() -> Result<Conn> {
        let (conn, num) = x11rb::connect(None).map_err(|e| anyhow!("cannot connect to the X display: {e}"))?;
        let setup = conn.setup();
        let screen = &setup.roots[num];
        let fmt = setup.pixmap_formats.iter().find(|f| f.depth == screen.root_depth);
        let bpp = fmt.map(|f| f.bits_per_pixel).unwrap_or(0);
        if bpp != 32 || setup.image_byte_order != x11rb::protocol::xproto::ImageOrder::LSB_FIRST {
            bail!("unsupported X pixel format (depth {}, {} bpp)", screen.root_depth, bpp);
        }
        let (root, root_w, root_h) = (screen.root, screen.width_in_pixels as u32, screen.height_in_pixels as u32);
        let randr15 = conn
            .randr_query_version(1, 5)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| (r.major_version, r.minor_version) >= (1, 5))
            .unwrap_or(false);
        Ok(Conn { conn, root, root_w, root_h, randr15 })
    }

    /// The primary monitor (RandR 1.5), or the whole root window when RandR cannot say.
    pub fn primary(&self) -> Result<DisplayInfo> {
        if self.randr15 {
            let reply = self.conn.randr_get_monitors(self.root, true)?.reply()?;
            let list: Vec<MonitorLite> = reply
                .monitors
                .iter()
                .map(|m| MonitorLite {
                    id: m.outputs.first().copied().unwrap_or(m.name),
                    primary: m.primary,
                    x: m.x as i32,
                    y: m.y as i32,
                    width: m.width as u32,
                    height: m.height as u32,
                })
                .collect();
            if let Some(m) = pick_primary(&list) {
                return Ok(DisplayInfo { id: m.id, x: m.x, y: m.y, width: m.width, height: m.height });
            }
        }
        if self.root_w == 0 || self.root_h == 0 {
            bail!("no display found to capture");
        }
        Ok(DisplayInfo { id: 0, x: 0, y: 0, width: self.root_w, height: self.root_h })
    }

    /// Grabs the display's rectangle from the root window as BGRX bytes (`width*height*4`).
    pub fn grab(&self, d: &DisplayInfo) -> Result<Vec<u8>> {
        let (w, h) = (d.width.min(u16::MAX as u32) as u16, d.height.min(u16::MAX as u32) as u16);
        let r = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, self.root, d.x as i16, d.y as i16, w, h, !0)?
            .reply()?;
        if r.data.len() < w as usize * h as usize * 4 {
            bail!("short image from X server");
        }
        Ok(r.data)
    }
}

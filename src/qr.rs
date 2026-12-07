//! shared terminal QR rendering. used by `tm app connect` (client pairing)
//! and `tm machine network invite` (federation pairing), with one implementation.

use anyhow::{Context, Result};

/// Render `text` as a terminal QR code using half-block characters so it
/// stays compact and scannable.
///
/// Half-block is what makes the modules square: a terminal cell is about twice
/// as tall as it is wide, so packing two vertical modules per cell cancels that
/// out. Rendered size is `width + 8` columns by `ceil((width + 8) / 2)` rows,
/// which is why payload bytes are the main lever on how much screen this eats.
///
/// `EcLevel::M` keeps the compact authenticated bootstrap large and
/// camera-friendly without returning to the oversized full-profile symbol.
/// Screen capture, terminal scaling, and camera focus can all obscure a few
/// modules even when the glyphs themselves are exact.
pub fn render_qr(text: &str) -> Result<String> {
    use qrcode::{EcLevel, QrCode};
    let code =
        QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M).context("encode QR")?;
    let width = code.width();
    let modules = code.to_colors();
    let dark = |x: i32, y: i32| -> bool {
        if x < 0 || y < 0 || x >= width as i32 || y >= width as i32 {
            return false;
        }
        modules[y as usize * width + x as usize] == qrcode::Color::Dark
    };
    // QR readers expect a four-module quiet zone around the symbol.
    let quiet = 4i32;
    let mut out = String::new();
    let lo = -quiet;
    let hi = width as i32 + quiet;
    let mut y = lo;
    while y < hi {
        for x in lo..hi {
            let top = dark(x, y);
            let bot = dark(x, y + 1);
            // Inverted: a "dark" QR module renders as a foreground block.
            out.push(match (top, bot) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        out.push('\n');
        y += 2;
    }
    Ok(out)
}

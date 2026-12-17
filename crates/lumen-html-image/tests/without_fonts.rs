#![cfg(not(feature = "text"))]

use lumen_html::paint::{NoFonts, TextShaper};
use lumen_html_image::{decode_png, encode_png, render_html};

#[test]
fn boxes_and_png_round_trip_without_a_font_backend() {
    let image = render_html(
        "<style>body{margin:0}div{width:8px;height:8px;background:#123456}</style><div></div>",
        8, 8, 1.0,
    ).unwrap();
    assert_eq!(&image.pixels[..4], &[0x12, 0x34, 0x56, 255]);
    assert_eq!(decode_png(&encode_png(&image)).unwrap(), image);
    assert!(NoFonts.shape("requires glyphs", 12.0).is_err());
}

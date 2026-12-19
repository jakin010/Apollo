use apollo_domain::Input;

pub(crate) fn image() -> Input {
    Input::Image(apollo_domain::Url {
        main: "https://example.com/a.png".into(),
        fallback: None,
    })
}

/// A `w`×`h` binary PPM image, its pixels varied by `seed`.
pub(crate) fn ppm(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let mut bytes = format!("P6\n{w} {h}\n255\n").into_bytes();
    for y in 0..h {
        for x in 0..w {
            bytes.extend([
                (x * 4) as u8 ^ seed,
                (y * 4) as u8,
                ((x + y) * 2) as u8 ^ seed,
            ]);
        }
    }
    bytes
}

use super::PaddleOcrVl;
use super::align::{is_fragment, similarity};
use super::line::Line;
use super::sizing::{DEFAULT_MAX_PIXELS, MIN_PIXELS, MODEL_MAX_PIXELS};

#[test]
fn fit_keeps_the_shape_on_the_patch_grid() {
    // Within range: each side rounded to a multiple of 28.
    assert_eq!(
        PaddleOcrVl::fit(640, 480, DEFAULT_MAX_PIXELS),
        Some((644, 476))
    );
    assert_eq!(
        PaddleOcrVl::fit(1920, 1080, DEFAULT_MAX_PIXELS),
        Some((1008, 560))
    );
    // Too big: scaled down to fit, keeping the shape.
    let (w, h) = PaddleOcrVl::fit(1920, 1080, 1_000_000).unwrap();
    assert_eq!((w % 28, h % 28), (0, 0));
    assert!(u64::from(w * h) <= 1_000_000, "{w}x{h}");
    assert!((f64::from(w) / f64::from(h) - 16.0 / 9.0).abs() < 0.05);
    // Too small: scaled up to the model's minimum.
    let (w, h) = PaddleOcrVl::fit(28, 28, DEFAULT_MAX_PIXELS).unwrap();
    assert_eq!((w, h), (392, 392));
    assert!(u64::from(w * h) >= MIN_PIXELS);
    // A 1-pixel-high strip is stretched to a patch row first.
    assert!(PaddleOcrVl::fit(100, 1, DEFAULT_MAX_PIXELS).is_some());
    // Too long and thin, or empty.
    assert_eq!(PaddleOcrVl::fit(30_000, 100, DEFAULT_MAX_PIXELS), None);
    assert_eq!(PaddleOcrVl::fit(0, 10, DEFAULT_MAX_PIXELS), None);
}

#[test]
fn max_pixels_is_capped_at_the_models_maximum() {
    let mut cfg =
        "[models.ocr]\narchitecture = \"paddleocr_vl\"\nrepo = \"PaddlePaddle/PaddleOCR-VL\""
            .parse::<apollo_config::Config>()
            .unwrap()
            .models
            .remove("ocr")
            .unwrap();
    assert_eq!(PaddleOcrVl::max_pixels(&cfg), DEFAULT_MAX_PIXELS);
    cfg.max_pixels = Some(10_000_000);
    assert_eq!(PaddleOcrVl::max_pixels(&cfg), MODEL_MAX_PIXELS);
    let (w, h) = PaddleOcrVl::fit(4000, 3000, PaddleOcrVl::max_pixels(&cfg)).unwrap();
    assert!(u64::from(w * h) <= MODEL_MAX_PIXELS);
}

#[test]
fn bands_overlap_so_every_short_line_lies_whole_in_one() {
    for height in [448, 449, 676, 1080, 2081] {
        let b = PaddleOcrVl::bands(height);
        assert_eq!(b[0].0, 0);
        assert_eq!(b[2].0 + b[2].1, height, "the last band reaches the bottom");
        // A line under a quarter of the height, anywhere, fits in a band.
        let line = height / 4 - 1;
        for top in 0..=height - line {
            assert!(
                b.iter().any(|&(t, h)| t <= top && top + line <= t + h),
                "{height}: a line at {top} fits no band"
            );
        }
    }
}

fn line(band: usize, text: &str, score: f32) -> Line {
    Line {
        band,
        text: text.into(),
        score,
    }
}

#[test]
fn merging_drops_cut_fragments_and_garbled_repeats() {
    // A line across two band edges: read whole by the middle band, cut
    // into a prefix and a suffix by the others.
    let rotated = vec![
        line(0, "STOP SPA", 0.24),
        line(1, "STOP SPAMMING ME", 0.65),
        line(2, "SPAMMING ME", 0.53),
    ];
    assert_eq!(Line::merge(rotated), ["STOP SPAMMING ME"]);
    // Read whole twice and garbled once, where a band cut the glyphs.
    let cut = vec![
        line(0, "你好世界 欢迎光临", 0.86),
        line(1, "你好世界 欢迎光临", 0.96),
        line(2, "你好世界欢迎无仙", 0.18),
    ];
    assert_eq!(Line::merge(cut), ["你好世界 欢迎光临"]);
    // Fragments scored above their whole line still give way to it.
    let fragments_first = vec![
        line(0, "STOP SP", 0.98),
        line(1, "STOP SPAMMING ME", 0.65),
        line(2, "MING ME", 0.97),
    ];
    assert_eq!(Line::merge(fragments_first), ["STOP SPAMMING ME"]);
    // Different lines stay, top to bottom; a line in the overlap of two
    // bands is read by both and kept once; a repeat in one band, or in
    // the top and bottom bands (which do not overlap), is another line.
    let meme = vec![
        line(0, "LOL", 0.9),
        line(0, "hey are you coming tonight?", 0.9),
        line(1, "hey are you coming tonight?", 0.9),
        line(1, "no, you are so stupid lol", 0.8),
        line(2, "ok see you at 8pm then", 0.9),
        line(2, "LOL", 0.9),
        line(2, "LOL", 0.9),
    ];
    assert_eq!(
        Line::merge(meme),
        [
            "LOL",
            "hey are you coming tonight?",
            "no, you are so stupid lol",
            "ok see you at 8pm then",
            "LOL",
            "LOL",
        ]
    );
}

#[test]
fn merging_does_not_depend_on_which_copy_scores_best() {
    // The middle band's copy loses to the top band's; the bottom band's
    // garbled copy still matches it through the middle one.
    let cut = vec![
        line(0, "你好世界 欢迎光临", 0.97),
        line(1, "你好世界 欢迎光临", 0.96),
        line(2, "你好世界欢迎无仙", 0.18),
    ];
    assert_eq!(Line::merge(cut), ["你好世界 欢迎光临"]);
    let suffix = vec![
        line(0, "STOP SPAMMING ME", 0.9),
        line(1, "STOP SPAMMING ME", 0.8),
        line(2, "SPAMMING ME", 0.7),
    ];
    assert_eq!(Line::merge(suffix), ["STOP SPAMMING ME"]);
    // A line read in the overlap stays in its place, whichever copy wins:
    // here the middle band's "bravo" outscores the top band's.
    let order = vec![
        line(0, "alpha one", 0.9),
        line(0, "bravo two", 0.5),
        line(0, "charlie three", 0.9),
        line(1, "bravo two", 0.9),
        line(1, "charlie three", 0.6),
        line(1, "delta four", 0.9),
    ];
    assert_eq!(
        Line::merge(order),
        ["alpha one", "bravo two", "charlie three", "delta four"]
    );
}

#[test]
fn look_alike_lines_keep_their_own_copies() {
    // Two different but similar lines, both read in the overlap; the
    // crossed pairing scores best line by line, the order does not allow it.
    let rounds = vec![
        line(0, "Round 1", 0.90),
        line(0, "Round 2", 0.99),
        line(1, "Round 1", 0.98),
        line(1, "Round 2", 0.95),
    ];
    assert_eq!(Line::merge(rounds), ["Round 1", "Round 2"]);
    // A short line above a longer one it starts.
    let ok = vec![
        line(0, "ok", 0.9),
        line(0, "ok bye", 0.9),
        line(1, "ok bye", 0.9),
    ];
    assert_eq!(Line::merge(ok), ["ok", "ok bye"]);
    let times = vec![
        line(0, "ok see you at 8pm", 0.9),
        line(0, "ok see you at 9pm", 0.9),
        line(1, "ok see you at 9pm", 0.95),
    ];
    assert_eq!(
        Line::merge(times),
        ["ok see you at 8pm", "ok see you at 9pm"]
    );
}

/// A list read perfectly in three bands of `per_band` lines each, each
/// band starting `step` lines below the one above it.
fn list(texts: &[String], per_band: usize, step: usize) -> Vec<Line> {
    (0..3)
        .flat_map(|band| {
            texts
                .iter()
                .skip(band * step)
                .take(per_band)
                .map(move |t| line(band, t, 0.9))
        })
        .collect()
}

#[test]
fn lists_of_look_alike_lines_lose_none() {
    let numbered = |prefix: &str, from: usize, to: usize| -> Vec<String> {
        (from..=to).map(|k| format!("{prefix}{k}")).collect()
    };
    // One line shared: Day 3 in the top two bands, Day 5 in the lower two.
    let days = numbered("Day ", 1, 7);
    assert_eq!(Line::merge(list(&days, 3, 2)), days[..7].to_vec());
    // Dense: four lines shared between neighbouring bands.
    let orders = numbered("Order #", 1001, 1016);
    assert_eq!(Line::merge(list(&orders, 8, 4)), orders);
    let episodes = numbered("Episode ", 1, 8);
    assert_eq!(Line::merge(list(&episodes, 4, 2)), episodes);
    // Prefixes of each other, one shared per overlap.
    let hello = vec![
        line(0, "hello", 0.9),
        line(0, "hello world", 0.9),
        line(1, "hello world", 0.9),
        line(1, "hello world again", 0.9),
        line(2, "hello world again", 0.9),
    ];
    assert_eq!(
        Line::merge(hello),
        ["hello", "hello world", "hello world again"]
    );
}

#[test]
fn repeated_names_do_not_pair_across_real_lines() {
    let l = |band, text| line(band, text, 0.9);
    let chat = vec![
        l(0, "Alice"),
        l(0, "anyone up?"),
        l(0, "Bob"),
        l(0, "yeah"),
        l(0, "Alice"),
        l(0, "lets play"),
        l(0, "Bob"),
        l(1, "Alice"),
        l(1, "lets play"),
        l(1, "Bob"),
        l(1, "what game"),
        l(1, "Alice"),
        l(1, "valorant"),
        l(1, "Bob"),
        l(2, "Alice"),
        l(2, "valorant"),
        l(2, "Bob"),
        l(2, "gg"),
    ];
    assert_eq!(
        Line::merge(chat),
        [
            "Alice", "anyone up?", "Bob", "yeah", "Alice", "lets play", "Bob", "what game",
            "Alice", "valorant", "Bob", "gg"
        ]
    );
    // A garbled cut line pairs with its own copy, not with a repeated
    // name across the lines in between.
    let cut = vec![
        l(0, "SALE"),
        line(0, "50% off everythinq", 0.2),
        l(1, "50% off everything"),
        l(1, "SALE"),
        line(2, "5O% off everythinq", 0.2),
        l(2, "SALE"),
    ];
    assert_eq!(Line::merge(cut), ["SALE", "50% off everything", "SALE"]);
}

#[test]
fn a_cut_line_is_one_lines_copy() {
    // The middle band's only line is the cut lower caption; it cannot
    // also be the upper one's copy.
    let meme = vec![
        line(0, "ME AT 9AM", 0.93),
        line(1, "ME AT 9PN", 0.21),
        line(2, "ME AT 9PM", 0.91),
    ];
    assert_eq!(Line::merge(meme), ["ME AT 9AM", "ME AT 9PM"]);
    // A band's only line, read with one uncertain token and no copy, is
    // kept: where it lies in the band is not known.
    let caption = vec![line(2, "you are worthless garbage", 0.3)];
    assert_eq!(Line::merge(caption), ["you are worthless garbage"]);
    // A garbled copy does not win for being longer.
    let day = vec![
        line(0, "Total", 0.9),
        line(0, "Day 1.", 0.2),
        line(1, "Day 1", 0.9),
        line(1, "Day 2", 0.9),
    ];
    assert_eq!(Line::merge(day), ["Total", "Day 1", "Day 2"]);
    // Ambiguous: a line that starts the next band's first line reads as
    // its slanted fragment, and merges into it (its words stay).
    let haha = vec![
        line(0, "look at my cat", 0.9),
        line(0, "haha", 0.9),
        line(1, "hahaha", 0.9),
        line(2, "hahaha", 0.9),
    ];
    assert_eq!(Line::merge(haha), ["look at my cat", "hahaha"]);
}

#[test]
fn repeated_lines_stay_where_they_are() {
    // "LOL" above "hello there" in the top band only, and below it in the
    // overlap of the lower bands: two lines, not one.
    let lol = vec![
        line(0, "LOL", 0.9),
        line(0, "hello there", 0.9),
        line(1, "hello there", 0.9),
        line(1, "LOL", 0.9),
        line(2, "LOL", 0.9),
    ];
    assert_eq!(Line::merge(lol), ["LOL", "hello there", "LOL"]);
    // A line only the middle band read goes where it read it: above the
    // line that follows it there.
    let missed = vec![
        line(0, "alpha one", 0.9),
        line(0, "charlie three", 0.9),
        line(1, "bravo two", 0.9),
        line(1, "charlie three", 0.9),
    ];
    assert_eq!(
        Line::merge(missed),
        ["alpha one", "bravo two", "charlie three"]
    );
}

#[test]
fn small_images_are_read_whole() {
    // Banded: tall enough, and half of it is at least the model's minimum.
    assert!(PaddleOcrVl::banded(1008, 560));
    assert!(PaddleOcrVl::banded(644, 476));
    // At the limits: exactly 448 high, and just above twice the minimum.
    assert!(PaddleOcrVl::banded(672, 448));
    assert!(PaddleOcrVl::banded(224, 1316));
    // Too short, or too small for a band to keep the image's scale.
    assert!(!PaddleOcrVl::banded(1316, 420));
    assert!(!PaddleOcrVl::banded(336, 448));
    assert!(!PaddleOcrVl::banded(224, 1288));
    let (w, h) = PaddleOcrVl::fit(1080, 1920, 150_000).unwrap();
    assert!(!PaddleOcrVl::banded(w, h), "{w}x{h}");
}

#[test]
fn similarity_is_one_minus_the_edit_distance_share() {
    let chars = |s: &str| s.chars().collect::<Vec<_>>();
    assert_eq!(similarity(&chars("abc"), &chars("abc")), 1.0);
    assert_eq!(similarity(&chars("abcd"), &chars("abxd")), 0.75);
    assert_eq!(similarity(&chars(""), &chars("ab")), 0.0);
    assert!(is_fragment(&chars("stopsp"), &chars("stopspamming")));
    assert!(is_fragment(&chars("mming"), &chars("stopspamming")));
    // Too short a share, not at an end, or longer than the line.
    assert!(!is_fragment(&chars("lol"), &chars("youaresostupidlol")));
    assert!(!is_fragment(&chars("pammi"), &chars("stopspamming")));
    assert!(!is_fragment(&chars("stopspamming"), &chars("stop")));
}

mod tiny {
    use candle_core::Device;

    use apollo_domain::DecodedImage;
    use apollo_domain::cancel::CancelToken;

    use crate::testing::{FakeHub, classifier, tiny_paddleocr_vl_repo};
    use crate::{ImageToText, InferenceError, LoadedModel, ModelFiles};

    #[test]
    fn the_tiny_paddleocr_vl_loads_through_the_fake_hub_and_reads_text_from_an_image_on_the_cpu() {
        let repo = tiny_paddleocr_vl_repo();
        let files: Vec<(&str, &[u8])> = repo.iter().map(|(n, b)| (*n, b.as_slice())).collect();
        let fake = FakeHub::new(&files, &[]);
        let cfg = classifier("paddleocr_vl", "max_tokens = 6\nmin_confidence = 0.0");
        let model = LoadedModel::load(
            &cfg,
            &ModelFiles::read(&cfg),
            &Device::Cpu,
            Some(fake.cache_dir()),
        )
        .unwrap();
        let LoadedModel::ImageToText(ocr) = model else {
            panic!("paddleocr_vl reads text");
        };
        let image = DecodedImage {
            width: 56,
            height: 28,
            data: (0..56 * 28 * 3u32).map(|i| (i * 37) as u8).collect(),
        };
        let text = ocr
            .read_cancellable(&[&image], &CancelToken::new())
            .unwrap()
            .remove(0);
        assert!(!text.is_empty());
        // Each word is one token, and reading stops at `max_tokens`.
        assert!(text.split_whitespace().count() <= 6, "{text}");
        assert_eq!(
            ocr.read_cancellable(&[&image], &CancelToken::new())
                .unwrap()
                .remove(0),
            text
        );
    }

    /// Loaded through the fake hub. A first token is never as likely as
    /// `min_confidence = 1.0`, so each band reads no token and leaves the
    /// whole budget to the next: every band runs. The hub's folder is kept
    /// for as long as the model.
    fn tiny_ocr() -> (FakeHub, super::PaddleOcrVl) {
        let repo = tiny_paddleocr_vl_repo();
        let files: Vec<(&str, &[u8])> = repo.iter().map(|(n, b)| (*n, b.as_slice())).collect();
        let fake = FakeHub::new(&files, &[]);
        let cfg = classifier("paddleocr_vl", "max_tokens = 6\nmin_confidence = 1.0");
        let ocr = super::PaddleOcrVl::load(fake.source(), &cfg, &Device::Cpu).unwrap();
        (fake, ocr)
    }

    /// Read in three bands: 448 high, and each half is above the model's minimum.
    fn banded_image() -> DecodedImage {
        DecodedImage {
            width: 672,
            height: 448,
            data: (0..672 * 448 * 3u32).map(|i| (i * 37) as u8).collect(),
        }
    }

    #[test]
    fn a_token_fired_after_the_first_band_stops_before_the_next() {
        let (_hub, ocr) = tiny_ocr();
        let token = CancelToken::new();
        let mut done = Vec::new();
        let result = ocr.read_image(&banded_image(), &token, &mut |band| {
            done.push(band);
            token.cancel();
        });
        assert!(
            matches!(result, Err(InferenceError::Cancelled)),
            "{result:?}"
        );
        assert_eq!(done, [0]);
    }

    #[test]
    fn a_never_fired_token_reads_every_band_and_gives_the_text_it_read() {
        let (_hub, ocr) = tiny_ocr();
        let image = banded_image();
        let mut done = Vec::new();
        let text = ocr
            .read_image(&image, &CancelToken::new(), &mut |band| done.push(band))
            .unwrap();
        assert_eq!(done, [0, 1, 2]);
        assert_eq!(
            ocr.read_cancellable(&[&image], &CancelToken::new())
                .unwrap(),
            [text]
        );
    }

    #[test]
    fn a_token_fired_before_the_call_reads_nothing() {
        let (_hub, ocr) = tiny_ocr();
        let token = CancelToken::new();
        token.cancel();
        let small = DecodedImage {
            width: 56,
            height: 28,
            data: vec![0; 56 * 28 * 3],
        };
        for image in [&banded_image(), &small] {
            let mut done = Vec::new();
            let result = ocr.read_image(image, &token, &mut |band| done.push(band));
            assert!(
                matches!(result, Err(InferenceError::Cancelled)),
                "{result:?}"
            );
            assert!(done.is_empty());
            let result = ocr.read_cancellable(&[image], &token);
            assert!(
                matches!(result, Err(InferenceError::Cancelled)),
                "{result:?}"
            );
        }
        assert!(ocr.read_cancellable(&[], &token).unwrap().is_empty());
    }
}

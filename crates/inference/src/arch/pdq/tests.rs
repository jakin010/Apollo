use apollo_config::ModelConfig;
use apollo_domain::{
    Classification, DecodedImage, HashList, Label, ListMatch, PerceptualHash, Prediction,
};

use super::hashing::box_1d;
use super::{
    DEFAULT_MAX_DISTANCE, DEFAULT_MIN_QUALITY, EntryMatch, HashIndex, ListEntry, PdqClassifier,
    PdqHash,
};
use crate::{ImageClassifier, ModelConfigExt, ModelFiles};

/// A deterministic test picture: smooth gradients plus a few shapes,
/// varied by `seed`.
fn picture(width: u32, height: u32, seed: u32) -> DecodedImage {
    let mut data = Vec::with_capacity((width * height * 3) as usize);
    let s = seed as f32;
    for y in 0..height {
        for x in 0..width {
            let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
            let wave = ((u * (3.0 + s) + v * (2.0 + s * 0.7)) * std::f32::consts::PI).sin();
            let disc = if ((u - 0.3 - 0.05 * s).powi(2) + (v - 0.6).powi(2)) < 0.03 {
                80.0
            } else {
                0.0
            };
            let block = if u > 0.6 && v < 0.35 + 0.03 * s {
                60.0
            } else {
                0.0
            };
            let base = 90.0 + 70.0 * wave + disc - block + 40.0 * u;
            let r = (base + 30.0 * v).clamp(0.0, 255.0) as u8;
            let g = base.clamp(0.0, 255.0) as u8;
            let b = (base - 20.0 * u).clamp(0.0, 255.0) as u8;
            data.extend([r, g, b]);
        }
    }
    DecodedImage {
        width,
        height,
        data,
    }
}

/// A nearest-neighbour resize, standing in for a re-encoded copy.
fn resized(img: &DecodedImage, width: u32, height: u32) -> DecodedImage {
    let mut data = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let sx = (x * img.width / width) as usize;
            let sy = (y * img.height / height) as usize;
            let i = (sy * img.width as usize + sx) * 3;
            data.extend_from_slice(&img.data[i..i + 3]);
        }
    }
    DecodedImage {
        width,
        height,
        data,
    }
}

/// Add deterministic per-pixel noise of ±`amount`.
fn noisy(img: &DecodedImage, amount: i32) -> DecodedImage {
    let mut state = 12345u32;
    let data = img
        .data
        .iter()
        .map(|&v| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let delta = (state >> 16) as i32 % (2 * amount + 1) - amount;
            (i32::from(v) + delta).clamp(0, 255) as u8
        })
        .collect();
    DecodedImage {
        data,
        ..img.clone()
    }
}

/// An integer-only test pattern, so its pixels are the same everywhere.
fn pattern(width: u32, height: u32) -> DecodedImage {
    let mut data = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let (u, v) = (x * 256 / width, y * 256 / height);
            let ring = ((u as i64 - 100).pow(2) + (v as i64 - 140).pow(2)) / 64;
            let block = if u > 160 && v < 90 { 70 } else { 0 };
            let base = (u + 2 * v + (ring % 64) as u32 + block) % 256;
            data.extend([
                base as u8,
                ((base * 3 + v) % 256) as u8,
                ((base + 255 - u) % 256) as u8,
            ]);
        }
    }
    DecodedImage {
        width,
        height,
        data,
    }
}

/// Hashes from Meta's reference C++ implementation
/// (facebook/ThreatExchange `pdq/cpp`, `pdqDihedralHash256esFromFloatLuma`,
/// built without FMA contraction) of [`pattern`] at these sizes, after
/// the same 512×512 resize for the larger one.
const REFERENCE: [(u32, u32, &str); 4] = [
    (
        640,
        480,
        "672167424c1f3739371137f3b98efb1eff168c6e80c930fe67dc67a126429008",
    ),
    (
        900,
        600,
        "67216742441f3739371137f3b98efb1eff168c6e80c930fe77dc67a126429008",
    ),
    (
        64,
        64,
        "67a16768441a3b3d371127b3b18efb1eff14466648dd50f637dc37a922c39808",
    ),
    (
        100,
        60,
        "6f016760465ab71f371123f3b98efb1efb16462fc8e130fe27dc23a1374b8080",
    ),
];

/// The reference's 8 dihedral hashes of `pattern(640, 480)`.
const REFERENCE_DIHEDRAL: [&str; 8] = [
    "672167424c1f3739371137f3b98efb1eff168c6e80c930fe67dc67a126429008",
    "03e11e71df9fe064e3c00331fd8e2073063dbb859454c267337bdc2767d2439b",
    "3a74cde8bb4a9d976a449d59ecdb51b4aa4326c5dd9c9a542289cd0b631f1aa2",
    "56b4b6db8aca4acef695a99ba8db8ad95368112fc10168cd662e768d3287e931",
    "6f2198bd4e1fc8c63711c80cf98e04e1ff16739080c9cf0177dc985e764a4f77",
    "3a743a171b4a626c624462a6ecdbae4baa43d93ad59c65ab228932f4231fe5dd",
    "03e1e18cdf9e1f9123c0fccedd8edf8c063c447a94543d98337923d867d2bc24",
    "76b44b26aacab531feb55664a8db75265369eed0c1019732662e9972328716ce",
];

#[test]
fn hashes_match_metas_reference() {
    for (w, h, want) in REFERENCE {
        let (hash, quality) = PdqHash::from_image(&pattern(w, h));
        assert_eq!(hash.to_string(), want, "{w}x{h}");
        assert_eq!(quality, 100, "{w}x{h}");
    }
    let (all, _) = PdqHash::dihedral(&pattern(640, 480));
    let got: Vec<String> = all.iter().map(PdqHash::to_string).collect();
    assert_eq!(got, REFERENCE_DIHEDRAL);
}

#[test]
fn dihedral_hashes_are_the_hashes_of_the_rotated_images() {
    // Rotating the pixels 90° clockwise lands close to one of the
    // image's rotation variants (the reference calls it "rotate 270": it
    // turns the other way). Not exactly: the filter and the sampling grid
    // see the rotated pixels at a different phase.
    let img = pattern(240, 240);
    let mut rotated = Vec::with_capacity(img.data.len());
    for y in 0..240usize {
        for x in 0..240usize {
            // Clockwise: out(x, y) = in(y, 239 - x).
            let (sx, sy) = (y, 239 - x);
            let i = (sy * 240 + sx) * 3;
            rotated.extend_from_slice(&img.data[i..i + 3]);
        }
    }
    let rotated = DecodedImage {
        data: rotated,
        ..img.clone()
    };
    let (variants, _) = PdqHash::dihedral(&img);
    let (plain, _) = PdqHash::from_image(&rotated);
    let distances: Vec<u32> = variants.iter().map(|v| v.distance(&plain)).collect();
    assert!(distances[3] <= DEFAULT_MAX_DISTANCE, "{distances:?}");
    for (i, d) in distances.iter().enumerate() {
        if i != 3 {
            assert!(*d > 60, "variant {i} is far: {distances:?}");
        }
    }
}

#[test]
fn identical_images_hash_identically() {
    let a = picture(640, 480, 1);
    let (h1, q1) = PdqHash::from_image(&a);
    let (h2, q2) = PdqHash::from_image(&a.clone());
    assert_eq!(h1, h2);
    assert_eq!(h1.distance(&h2), 0);
    assert_eq!(q1, q2);
    assert!(q1 >= 50, "a detailed picture is good quality (got {q1})");
    // About half the bits are set (above the median).
    let ones: u32 = h1.0.iter().map(|w| w.count_ones()).sum();
    assert!((120..=128).contains(&ones), "{ones} bits set");
}

#[test]
fn edited_copies_are_close_and_other_pictures_far() {
    let a = picture(640, 480, 1);
    let (h, _) = PdqHash::from_image(&a);
    for (what, copy) in [
        ("resized", resized(&a, 320, 240)),
        ("upscaled", resized(&a, 1280, 960)),
        ("noisy", noisy(&a, 12)),
        ("squashed", resized(&a, 480, 480)),
    ] {
        let d = h.distance(&PdqHash::from_image(&copy).0);
        assert!(d <= 20, "{what}: distance {d}");
    }
    for seed in 2..6 {
        let d = h.distance(&PdqHash::from_image(&picture(640, 480, seed)).0);
        assert!(d >= 60, "seed {seed}: distance {d}");
    }
}

#[test]
fn large_images_are_reduced_first() {
    let a = picture(2400, 1800, 3);
    let small = resized(&a, 600, 450);
    let d = PdqHash::from_image(&a)
        .0
        .distance(&PdqHash::from_image(&small).0);
    assert!(d <= 20, "distance {d}");
}

#[test]
fn flat_images_are_low_quality() {
    let flat = DecodedImage {
        width: 100,
        height: 80,
        data: vec![128; 100 * 80 * 3],
    };
    let (_, q) = PdqHash::from_image(&flat);
    assert_eq!(q, 0);
    // Degenerate sizes do not panic.
    let one = DecodedImage {
        width: 1,
        height: 1,
        data: vec![0; 3],
    };
    PdqHash::from_image(&one);
    let empty = DecodedImage {
        width: 0,
        height: 0,
        data: vec![],
    };
    assert_eq!(PdqHash::from_image(&empty).1, 0);
}

#[test]
fn hashes_round_trip_as_hex() {
    let (h, _) = PdqHash::from_image(&picture(300, 200, 4));
    let hex = h.to_string();
    assert_eq!(hex.len(), 64);
    assert_eq!(hex.parse::<PdqHash>().unwrap(), h);
    // Most significant first: bit 255 is the first hex digit's top bit.
    let mut top = PdqHash::default();
    top.set(255);
    assert!(top.to_string().starts_with('8'));
    let mut bottom = PdqHash::default();
    bottom.set(0);
    assert!(bottom.to_string().ends_with('1'));
    assert!("xyz".parse::<PdqHash>().is_err());
    assert!("g".repeat(64).parse::<PdqHash>().is_err());
}

#[test]
fn box_filter_matches_a_direct_moving_average() {
    let input: Vec<f32> = (0..20).map(|i| (i * i % 7) as f32).collect();
    for window in 1..8 {
        let mut out = vec![0f32; 20];
        box_1d(&input, &mut out, 0, 1, 20, window);
        // Reference: output i averages input[i - (window - half) ..= i + (half - 1)],
        // clipped to the ends, with half = (window + 2) / 2.
        let half = (window + 2) / 2;
        for (i, got) in out.iter().enumerate() {
            let lo = i.saturating_sub(window - half);
            let hi = (i + half - 1).min(19);
            let want: f32 = input[lo..=hi].iter().sum::<f32>() / (hi - lo + 1) as f32;
            assert!(
                (got - want).abs() < 1e-4,
                "window {window} at {i}: {got} vs {want}"
            );
        }
    }
}

#[test]
fn hash_list_entries_become_the_hashes_they_spell() {
    let upper = "0123456789ABCDEF".repeat(4);
    let HashList(entries) = format!("{upper} 1\n{} 2\n", "0".repeat(64))
        .parse()
        .unwrap();
    let list: Vec<ListEntry> = entries.iter().map(ListEntry::from).collect();
    assert_eq!(list[0].hash, PdqHash([0x0123_4567_89ab_cdef; 4]));
    assert_eq!(list[0].hash.to_string(), upper.to_lowercase());
    assert_eq!(list[0].category, 1);
    assert_eq!(list[1].hash, PdqHash::default());
    assert_eq!(list[1].category, 2);
    assert_eq!(
        "abc".parse::<PdqHash>().unwrap_err(),
        "'abc' is not a PDQ hash (64 hex digits)"
    );
    let mut top = PdqHash::default();
    top.set(255);
    assert_eq!(top.to_string().parse(), Ok(top));
}

#[test]
fn the_classifier_reports_matching_categories() {
    let a = picture(640, 480, 1);
    let (ha, _) = PdqHash::from_image(&a);
    let (hb, _) = PdqHash::from_image(&picture(640, 480, 5));
    let classifier = PdqClassifier {
        list: HashIndex::new(
            0,
            "",
            vec![
                ListEntry {
                    hash: ha,
                    category: 1,
                },
                ListEntry {
                    hash: hb,
                    category: 2,
                },
            ],
        ),
        database: false,
        labels: vec![
            Label {
                id: 1,
                name: "known".into(),
            },
            Label {
                id: 2,
                name: "other".into(),
            },
        ],
        max_distance: DEFAULT_MAX_DISTANCE,
        min_quality: DEFAULT_MIN_QUALITY,
        rotations: true,
        emit_hashes: false,
    };
    let copy = resized(&a, 320, 240);
    let flat = DecodedImage {
        width: 64,
        height: 64,
        data: vec![10; 64 * 64 * 3],
    };
    let out = classifier
        .classify(&[&a, &copy, &picture(640, 480, 9), &flat])
        .unwrap();
    assert_eq!(out[0].predictions, [Prediction::new(1, "known", 1.0)]);
    assert_eq!(out[1].predictions.len(), 1);
    let p = &out[1].predictions[0];
    assert_eq!((p.label, p.name.as_str()), (1, "known"));
    assert!(p.score > 1.0 - 31.0 / 256.0 && p.score < 1.0, "{}", p.score);
    assert!(out[2].predictions.is_empty(), "{:?}", out[2]);
    assert!(out[3].predictions.is_empty(), "low quality never matches");
    // ... and says so, unlike an image that was checked and is clean.
    assert!(out[3].low_quality);
    assert!(out[..3].iter().all(|c| !c.low_quality));
    assert!(out.iter().all(|c| c.hashes.is_empty()), "not asked to");
    // Each match names the list entry it came from (not the image's
    // hash), with the distance its score was made from.
    assert_eq!(
        out[0].matches,
        [ListMatch {
            hash: ha.to_string(),
            category: 1,
            distance: 0,
            at: 0.0,
        }]
    );
    let m = &out[1].matches;
    assert_eq!(m.len(), 1);
    assert_eq!(
        (m[0].hash.as_str(), m[0].category),
        (ha.to_string().as_str(), 1)
    );
    assert!(m[0].distance > 0 && m[0].distance <= DEFAULT_MAX_DISTANCE);
    assert_eq!(p.score, 1.0 - m[0].distance as f32 / 256.0);
    assert!(out[2].matches.is_empty() && out[3].matches.is_empty());
}

#[test]
fn each_category_reports_its_closest_entry_and_ties_go_to_the_lowest_hash() {
    let input = PdqHash([0; 4]);
    // Two bits from the input, as hex: the first ends in `3`, the second
    // has its `3` in the 16th digit, so it is the higher hash although
    // its words compare lower.
    let low = PdqHash([0b11, 0, 0, 0]);
    let high = PdqHash([0, 0, 0, 0b11]);
    assert!(low.to_string() < high.to_string() && low > high);
    let entry = |hash, category| ListEntry { hash, category };
    let entries = vec![
        entry(PdqHash([0b111, 0, 0, 0]), 1),
        entry(high, 1),
        entry(low, 1),
        entry(PdqHash([0, 0b1, 0, 0]), 2),
        entry(PdqHash([u64::MAX, 0, 0, 0]), 3),
    ];
    let best = |list: &[ListEntry]| {
        let index = HashIndex::new(0, "", list.to_vec());
        let found = index.matches(&[PdqHash([u64::MAX; 4]), input], 31);
        found
            .into_iter()
            .map(|(c, m)| (c, m.entry.hash, m.entry.category, m.distance))
            .collect::<Vec<_>>()
    };
    let expected = vec![(1, low, 1, 2), (2, PdqHash([0, 0b1, 0, 0]), 2, 1)];
    // The closest of the input's variants counts; category 3 is too far.
    assert_eq!(best(&entries), expected);
    // The same whatever the order of the list.
    let mut reversed = entries.clone();
    reversed.reverse();
    assert_eq!(best(&reversed), expected);
    // The scores are the closest distances, as before.
    let index = HashIndex::new(0, "", entries);
    let matches = index.matches(&[input], 31);
    assert_eq!(
        EntryMatch::predictions(&matches, &[]),
        [
            Prediction::new(2, "", 1.0 - 1.0 / 256.0),
            Prediction::new(1, "", 1.0 - 2.0 / 256.0),
        ]
    );
    assert_eq!(
        EntryMatch::list_matches(&matches),
        [
            ListMatch {
                hash: low.to_string(),
                category: 1,
                distance: 2,
                at: 0.0,
            },
            ListMatch {
                hash: PdqHash([0, 0b1, 0, 0]).to_string(),
                category: 2,
                distance: 1,
                at: 0.0,
            },
        ]
    );
}

#[test]
fn the_classifier_emits_the_hash_it_computed() {
    let a = picture(640, 480, 1);
    let (want, quality) = PdqHash::from_image(&a);
    let flat = DecodedImage {
        width: 64,
        height: 64,
        data: vec![10; 64 * 64 * 3],
    };
    for rotations in [true, false] {
        let classifier = PdqClassifier {
            list: HashIndex::new(
                0,
                "",
                vec![ListEntry {
                    hash: want,
                    category: 1,
                }],
            ),
            database: false,
            labels: vec![Label {
                id: 1,
                name: "known".into(),
            }],
            max_distance: DEFAULT_MAX_DISTANCE,
            min_quality: DEFAULT_MIN_QUALITY,
            rotations,
            emit_hashes: true,
        };
        let out = classifier
            .classify(&[&a, &picture(640, 480, 9), &flat])
            .unwrap();
        // Variant 0: the hash `PdqHash::from_image` (and `apollo hash`) gives.
        assert_eq!(
            out[0].hashes,
            [PerceptualHash {
                hash: want.to_string(),
                quality,
                at: 0.0,
            }],
            "rotations {rotations}"
        );
        assert_eq!(out[0].predictions.len(), 1);
        // Also without a match.
        let (other, _) = PdqHash::from_image(&picture(640, 480, 9));
        assert!(out[1].predictions.is_empty());
        assert_eq!(out[1].hashes[0].hash, other.to_string());
        // Below `min_quality`: no hash.
        let low = Classification {
            low_quality: true,
            ..Classification::default()
        };
        assert_eq!(out[2], low, "rotations {rotations}");
    }
}

#[test]
fn a_database_list_matches_in_the_engine_as_a_file_list_does_in_the_worker() {
    let a = picture(640, 480, 1);
    let (ha, _) = PdqHash::from_image(&a);
    let (hb, _) = PdqHash::from_image(&picture(640, 480, 5));
    let entries = vec![
        ListEntry {
            hash: ha,
            category: 1,
        },
        ListEntry {
            hash: hb,
            category: 9,
        },
    ];
    let cfg = |source: &str| -> ModelConfig {
        format!("[models.m]\narchitecture = \"pdq\"\ncategories = {{ 1 = \"known\" }}\n{source}")
            .parse::<apollo_config::Config>()
            .unwrap()
            .models
            .remove("m")
            .unwrap()
    };
    let db = cfg("hash_source = \"database\"\nlist = \"l\"\nemit_hashes = true\n");
    let worker = PdqClassifier::load(&db, &ModelFiles::default()).unwrap();
    let copy = resized(&a, 320, 240);
    let flat = DecodedImage {
        width: 64,
        height: 64,
        data: vec![10; 64 * 64 * 3],
    };
    let images = [&a, &copy, &picture(640, 480, 9), &flat];
    let mut out = worker.classify(&images).unwrap();
    // The worker only hashes: all 8 variants, and the emitted hash.
    assert!(out.iter().all(|c| c.predictions.is_empty()));
    assert_eq!(out[0].match_hashes.len(), 8);
    assert_eq!(out[0].match_hashes[0], ha.0);
    assert_eq!(out[0].hashes[0].hash, ha.to_string());
    let low = Classification {
        low_quality: true,
        ..Classification::default()
    };
    assert_eq!(out[3], low, "below min_quality");

    // Matched against the index, as the same list in a file matches.
    let file = PdqClassifier {
        list: HashIndex::new(0, "", entries.clone()),
        database: false,
        labels: db.category_labels().unwrap(),
        max_distance: DEFAULT_MAX_DISTANCE,
        min_quality: DEFAULT_MIN_QUALITY,
        rotations: true,
        emit_hashes: true,
    };
    let want = file.classify(&images).unwrap();
    let index = HashIndex::new(7, "e", entries);
    for (c, want) in out.iter_mut().zip(&want) {
        index.match_hashes(&db, c).unwrap();
        assert!(c.match_hashes.is_empty());
        assert_eq!(c.list_version, Some(7));
        assert_eq!(c.list_epoch.as_deref(), Some("e"));
        assert_eq!((want.list_version, &want.list_epoch), (None, &None));
        assert_eq!(c.predictions, want.predictions);
        assert_eq!(c.matches, want.matches);
        assert_eq!(c.hashes, want.hashes);
        assert_eq!(c.low_quality, want.low_quality);
    }
    assert!(out[3].low_quality);
    assert_eq!(out[0].predictions, [Prediction::new(1, "known", 1.0)]);
    assert_eq!(out[0].matches[0].hash, ha.to_string());
    // A category the model doesn't name keeps its id, with no name.
    let mut b = worker.classify(&[&picture(640, 480, 5)]).unwrap();
    index.match_hashes(&db, &mut b[0]).unwrap();
    assert_eq!(b[0].predictions, [Prediction::new(9, "", 1.0)]);
}

#[test]
fn an_entry_is_found_by_its_hash_wherever_it_stands() {
    // In `PdqHash` order, which compares word 0 first.
    let list = [
        entry([2, 9, 0, 0], 1),
        entry([4, 0, 0, 0], 2),
        entry([4, 0, 0, 1], 3),
        entry([6, 0, 0, 0], 4),
    ];
    let index = HashIndex::new(1, "e", list.to_vec());
    for e in list {
        assert_eq!(index.entry(&e.hash), Some(e));
    }
    for words in [[0; 4], [2, 9, 0, 1], [5, 0, 0, 0], [7, 0, 0, 0]] {
        assert_eq!(index.entry(&PdqHash(words)), None, "{words:?}");
    }
    assert_eq!(HashIndex::default().entry(&PdqHash([4, 0, 0, 0])), None);
}

/// The stored hash the `rematch` tests match again.
const STORED: PdqHash = PdqHash([0; 4]);

fn entry(words: [u64; 4], category: u32) -> ListEntry {
    ListEntry {
        hash: PdqHash(words),
        category,
    }
}

/// A `pdq` model with a database list, naming categories 1 and 2.
fn database_model() -> ModelConfig {
    "[models.m]\narchitecture = \"pdq\"\nhash_source = \"database\"\nlist = \"l\"\n\
     categories = { 1 = \"one\", 2 = \"two\" }\n"
        .parse::<apollo_config::Config>()
        .unwrap()
        .models
        .remove("m")
        .unwrap()
}

/// An index of `entries`, in hash order as the engine's copies are.
fn sorted_index(version: u64, epoch: &str, entries: &[ListEntry]) -> HashIndex {
    let mut entries = entries.to_vec();
    entries.sort_by_key(|e| e.hash);
    HashIndex::new(version, epoch, entries)
}

/// The result of an image with these variants, matched against `old`.
fn matched(old: &[ListEntry], variants: &[PdqHash]) -> Classification {
    let mut c = Classification {
        match_hashes: variants.iter().map(|h| h.0).collect(),
        ..Classification::default()
    };
    sorted_index(1, "old", old)
        .match_hashes(&database_model(), &mut c)
        .unwrap();
    c
}

/// `c` matched again against `new`, by its upright hash [`STORED`]. Checks
/// that the result names the new list and that its predictions say what its
/// matches do.
fn rematched(mut c: Classification, new: &[ListEntry]) -> Vec<(PdqHash, u32, u32)> {
    let index = sorted_index(1, "new", new);
    let found = index.matches(&[STORED], DEFAULT_MAX_DISTANCE);
    index.rematch(&database_model(), &mut c, &found).unwrap();
    assert_eq!(c.list_version, Some(1));
    assert_eq!(c.list_epoch.as_deref(), Some("new"));
    let mut want: Vec<Prediction> = c
        .matches
        .iter()
        .map(|m| {
            let name = ["", "one", "two"].get(m.category as usize).unwrap_or(&"");
            Prediction::new(m.category, *name, 1.0 - m.distance as f32 / 256.0)
        })
        .collect();
    want.sort_by(|a, b| b.score.total_cmp(&a.score));
    assert_eq!(c.predictions, want);
    c.matches
        .iter()
        .map(|m| (m.hash.parse().unwrap(), m.category, m.distance))
        .collect()
}

#[test]
fn a_result_matched_again_against_the_same_entries_stays_the_same() {
    let entries = [
        entry([0b1, 0, 0, 0], 2),
        entry([0b11, 0, 0, 0], 1),
        entry([0, 0b111, 0, 0], 1),
        entry([u64::MAX, 0, 0, 0], 9),
    ];
    let index = sorted_index(3, "e", &entries);
    // Category 9 matches through the second variant only.
    for variants in [vec![STORED], vec![STORED, PdqHash([u64::MAX, 0, 0, 0])]] {
        let mut c = Classification {
            match_hashes: variants.iter().map(|h| h.0).collect(),
            ..Classification::default()
        };
        index.match_hashes(&database_model(), &mut c).unwrap();
        assert_eq!(c.matches.len(), variants.len() + 1);
        let before = c.clone();
        let found = index.matches(&[STORED], DEFAULT_MAX_DISTANCE);
        index.rematch(&database_model(), &mut c, &found).unwrap();
        assert_eq!(c, before);
    }
}

#[test]
fn a_stored_match_stands_only_while_its_entry_exists() {
    let kept = entry([0b1, 0, 0, 0], 1);
    let removed = entry([0b11, 0, 0, 0], 2);
    let c = matched(&[kept, removed], &[STORED]);
    assert_eq!(c.matches.len(), 2);
    assert_eq!(rematched(c.clone(), &[kept]), [(kept.hash, 1, 1)]);
    assert_eq!(rematched(c, &[]), []);

    // A stored hash that isn't one names no entry.
    let mut broken = matched(&[kept], &[STORED]);
    broken.matches[0].hash = "xyz".into();
    assert_eq!(rematched(broken, &[]), []);
}

#[test]
fn a_stored_match_follows_its_entry_to_another_category() {
    let old = entry([0b1, 0, 0, 0], 1);
    let moved = entry([0b1, 0, 0, 0], 2);
    let c = matched(&[old], &[STORED]);
    assert_eq!(rematched(c, &[moved]), [(moved.hash, 2, 1)]);

    // Into a category that has a match: the better of the two stays.
    let other = entry([0b111, 0, 0, 0], 2);
    let c = matched(&[old, other], &[STORED]);
    assert_eq!(c.matches.len(), 2);
    assert_eq!(rematched(c, &[moved, other]), [(moved.hash, 2, 1)]);
}

#[test]
fn a_new_entry_within_the_distance_is_added() {
    let old = entry([0b1, 0, 0, 0], 1);
    let new = entry([0b11, 0, 0, 0], 2);
    let far = entry([u64::MAX, 0, 0, 0], 3);
    let c = matched(&[old], &[STORED]);
    assert_eq!(
        rematched(c, &[old, new, far]),
        [(old.hash, 1, 1), (new.hash, 2, 2)]
    );
    // Also to a result that matched nothing.
    assert_eq!(
        rematched(matched(&[], &[STORED]), &[new, far]),
        [(new.hash, 2, 2)]
    );
}

#[test]
fn of_an_old_and_a_new_entry_in_one_category_the_better_match_wins() {
    let closer = entry([0b1, 0, 0, 0], 1);
    let farther = entry([0b111, 0, 0, 0], 1);
    // As far apart from the input; the first is the lower hash as written.
    let low = entry([0b11, 0, 0, 0], 1);
    let high = entry([0, 0, 0, 0b11], 1);
    for (old, new, best) in [
        (closer, farther, (closer.hash, 1, 1)),
        (farther, closer, (closer.hash, 1, 1)),
        (low, high, (low.hash, 1, 2)),
        (high, low, (low.hash, 1, 2)),
    ] {
        let c = matched(&[old], &[STORED]);
        assert_eq!(rematched(c, &[old, new]), [best]);
    }
}

#[test]
fn nothing_stored_and_nothing_found_gives_no_predictions() {
    assert_eq!(rematched(matched(&[], &[STORED]), &[]), []);
    let far = entry([u64::MAX, 0, 0, 0], 1);
    assert_eq!(rematched(matched(&[far], &[STORED]), &[far]), []);
}

#[test]
fn a_match_through_a_rotated_variant_stands_while_its_entry_exists() {
    let rotated = PdqHash([u64::MAX, 0, 0, 0]);
    let listed = entry([u64::MAX << 1, 0, 0, 0], 1);
    let c = matched(&[listed], &[STORED, rotated]);
    assert_eq!(c.matches.len(), 1);
    // The stored hash alone doesn't reach the entry.
    assert_eq!(rematched(c.clone(), &[listed]), [(listed.hash, 1, 1)]);
    assert_eq!(rematched(c, &[]), []);

    // Closer through the variant than upright: the stored distance stays.
    let near = entry([0b111, 0, 0, 0], 1);
    let c = matched(&[near], &[STORED, PdqHash([0b11, 0, 0, 0])]);
    assert_eq!(rematched(c, &[near]), [(near.hash, 1, 1)]);
}

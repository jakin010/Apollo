//! Weights files for tiny test models. Candle fills a new `VarMap` from an
//! unseeded random generator, so tiny models are refilled here with values
//! that depend only on each variable's name and position: the same bytes on
//! every machine, thread count and run, which the golden fixtures need.

use std::path::Path;

use candle_core::Tensor;
use candle_nn::VarMap;

/// The bytes of the safetensors file `write` saves to the path it is given,
/// such as `|path| vars.save(path).unwrap()` for a `VarMap`.
pub fn safetensors(write: impl FnOnce(&Path)) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model.safetensors");
    write(&path);
    std::fs::read(path).unwrap()
}

/// The safetensors bytes of `vars` after every variable is refilled with
/// [`value`]s, in name order.
pub fn deterministic_safetensors(vars: &VarMap) -> Vec<u8> {
    {
        let data = vars.data().lock().unwrap();
        let mut names: Vec<&String> = data.keys().collect();
        names.sort();
        for name in names {
            let var = &data[name];
            let values: Vec<f32> = (0..var.elem_count())
                .map(|index| value(name, index as u64))
                .collect();
            let tensor = Tensor::from_vec(values, var.shape(), var.device())
                .unwrap()
                .to_dtype(var.dtype())
                .unwrap();
            var.set(&tensor).unwrap();
        }
    }
    safetensors(|path| vars.save(path).unwrap())
}

/// The value at `index` of the variable `name`: a multiple of 2^-22 in
/// [-0.125, 0.125), or 1 plus that for a norm's scale, so layer norms keep
/// their input near its size. Every step is exact in f32, so the value is
/// the same on every machine.
fn value(name: &str, index: u64) -> f32 {
    let bits = splitmix64(fnv1a(name).wrapping_add(index.wrapping_mul(0x9E37_79B9_7F4A_7C15)));
    let unit = (bits >> 44) as f32 / (1u64 << 20) as f32 - 0.5;
    let small = unit * 0.25;
    let lower = name.to_ascii_lowercase();
    if lower.contains("norm") && lower.ends_with(".weight") {
        1.0 + small
    } else {
        small
    }
}

fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn splitmix64(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use candle_core::{DType, Device};
    use candle_nn::VarBuilder;

    use super::*;

    fn tiny_vars() -> VarMap {
        let vars = VarMap::new();
        let vb = VarBuilder::from_varmap(&vars, DType::F32, &Device::Cpu);
        candle_nn::linear(4, 3, vb.pp("dense")).unwrap();
        candle_nn::layer_norm(3, 1e-5, vb.pp("LayerNorm")).unwrap();
        vars
    }

    #[test]
    fn values_depend_only_on_the_name_and_the_index() {
        assert_eq!(value("a.weight", 3), value("a.weight", 3));
        assert_ne!(value("a.weight", 3), value("a.weight", 4));
        assert_ne!(value("a.weight", 3), value("b.weight", 3));
        // Pinned, so a change to the generator shows up here before it
        // silently changes every golden fixture.
        assert_eq!(value("dense.weight", 0).to_bits(), 0x3df1_3b20);
    }

    #[test]
    fn values_are_small_and_norm_scales_are_near_one() {
        for index in 0..1000 {
            let plain = value("dense.weight", index);
            assert!((-0.125..0.125).contains(&plain), "{plain}");
            let scale = value("LayerNorm.weight", index);
            assert!((0.875..1.125).contains(&scale), "{scale}");
            let bias = value("LayerNorm.bias", index);
            assert!((-0.125..0.125).contains(&bias), "{bias}");
        }
    }

    #[test]
    fn two_var_maps_of_one_shape_give_the_same_bytes() {
        assert_eq!(
            deterministic_safetensors(&tiny_vars()),
            deterministic_safetensors(&tiny_vars())
        );
    }
}

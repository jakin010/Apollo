//! The memory budgets of F-004/R-31: the pools the models' memory comes
//! from, each with its limit and footprint. In M1 they are shown in status
//! only; `[app].max_memory` stays the runtime gate, and no load is refused on
//! a budget.

use std::collections::{BTreeMap, BTreeSet};

use candle_core::Device;

use apollo_domain::model::DeviceSpec;

use crate::dto::budget_status::BudgetStatus;
use crate::limits::memory;

/// This host's memory pools and what each holds now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MemoryBudget {
    platform: Platform,
    /// `[app].max_memory`; `None` when it is 0 (no cap).
    max_memory: Option<u64>,
    /// Physical memory, when it can be read.
    ram: Option<u64>,
    /// The process's memory: `phys_footprint` on macOS, RSS elsewhere.
    footprint: Option<u64>,
    /// The Metal device's memory, read on Apple Silicon when a model has it
    /// open.
    metal: Option<MetalMemory>,
    /// Each open CUDA ordinal's memory.
    cuda: BTreeMap<usize, CudaMemory>,
}

/// Which memory pools a host has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Platform {
    /// One unified pool for the CPU and the GPU.
    AppleSilicon,
    /// A CPU pool, and one per CUDA device; Metal on an Intel Mac has none.
    LinuxOrIntelMac,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MetalMemory {
    /// `currentAllocatedSize`.
    allocated: u64,
    /// `recommendedMaxWorkingSetSize`.
    working_set: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CudaMemory {
    total: u64,
    free: u64,
}

impl Platform {
    pub(crate) fn current() -> Self {
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Self::AppleSilicon
        } else {
            Self::LinuxOrIntelMac
        }
    }
}

impl MemoryBudget {
    /// Reads this host's memory now, and the memory of the `devices` the
    /// models have open.
    pub(crate) fn read(max_memory: Option<u64>, devices: &[(DeviceSpec, Device)]) -> Self {
        let platform = Platform::current();
        Self {
            platform,
            max_memory,
            ram: physical_memory(),
            footprint: memory::current_memory_bytes(),
            metal: match platform {
                Platform::AppleSilicon => Self::read_metal(devices),
                Platform::LinuxOrIntelMac => None,
            },
            cuda: Self::read_cuda(devices),
        }
    }

    /// One budget per pool, each listing the `models` (label and the device
    /// it has open) whose memory comes from it:
    /// - Apple Silicon: one `unified` budget of `min(max_memory, RAM)`
    ///   holding every model, with footprint `phys_footprint`. When a model
    ///   has Metal open, its Metal part is also shown against
    ///   `recommendedMaxWorkingSetSize`.
    /// - Linux and Intel Macs: the `cpu` budget of `max_memory` (the RAM
    ///   when it is 0), footprint RSS on Linux and `phys_footprint` on an
    ///   Intel Mac (the reader `max_memory` uses), and one `cuda:N` budget
    ///   per open CUDA ordinal, of its total memory whatever `max_memory`
    ///   says, footprint total minus free. Models on Metal (an Intel Mac) have no budget.
    pub(crate) fn statuses(&self, models: &[(String, DeviceSpec)]) -> Vec<BudgetStatus> {
        match self.platform {
            Platform::AppleSilicon => vec![self.unified(models)],
            Platform::LinuxOrIntelMac => {
                let mut budgets = vec![self.cpu(models)];
                budgets.extend(self.cuda_budgets(models));
                budgets
            }
        }
    }

    fn unified(&self, models: &[(String, DeviceSpec)]) -> BudgetStatus {
        let on_metal = models
            .iter()
            .any(|(_, device)| matches!(device, DeviceSpec::Metal(_)));
        let metal = self.metal.filter(|_| on_metal);
        BudgetStatus {
            name: "unified".to_string(),
            limit_bytes: self.capped_ram(),
            footprint_bytes: self.footprint,
            metal_bytes: metal.map(|m| m.allocated),
            metal_limit_bytes: metal.map(|m| m.working_set),
            models: models.iter().map(|(label, _)| label.clone()).collect(),
        }
    }

    fn cpu(&self, models: &[(String, DeviceSpec)]) -> BudgetStatus {
        BudgetStatus {
            name: "cpu".to_string(),
            limit_bytes: self.max_memory.or(self.ram),
            footprint_bytes: self.footprint,
            metal_bytes: None,
            metal_limit_bytes: None,
            models: labels_on(models, |device| *device == DeviceSpec::Cpu),
        }
    }

    fn cuda_budgets(&self, models: &[(String, DeviceSpec)]) -> Vec<BudgetStatus> {
        let ordinals: BTreeSet<usize> = models
            .iter()
            .filter_map(|(_, device)| match device {
                DeviceSpec::Cuda(ordinal) => Some(*ordinal),
                _ => None,
            })
            .collect();
        ordinals
            .into_iter()
            .map(|ordinal| {
                let read = self.cuda.get(&ordinal);
                BudgetStatus {
                    name: format!("cuda:{ordinal}"),
                    limit_bytes: read.map(|m| m.total),
                    footprint_bytes: read.map(|m| m.total.saturating_sub(m.free)),
                    metal_bytes: None,
                    metal_limit_bytes: None,
                    models: labels_on(models, |device| *device == DeviceSpec::Cuda(ordinal)),
                }
            })
            .collect()
    }

    /// `min(max_memory, RAM)`, where an unset `max_memory` is no cap.
    fn capped_ram(&self) -> Option<u64> {
        match (self.max_memory, self.ram) {
            (Some(cap), Some(ram)) => Some(cap.min(ram)),
            (cap, ram) => cap.or(ram),
        }
    }

    /// Every handle of one GPU is the same `MTLDevice` in a process, so one
    /// open Metal device tells what the GPU holds for the whole process.
    #[cfg(target_os = "macos")]
    fn read_metal(devices: &[(DeviceSpec, Device)]) -> Option<MetalMemory> {
        devices.iter().find_map(|(_, device)| match device {
            Device::Metal(metal) => {
                let device = metal.device();
                Some(MetalMemory {
                    allocated: device.current_allocated_size() as u64,
                    working_set: device.recommended_max_working_set_size() as u64,
                })
            }
            _ => None,
        })
    }

    #[cfg(not(target_os = "macos"))]
    fn read_metal(_devices: &[(DeviceSpec, Device)]) -> Option<MetalMemory> {
        None
    }

    /// One read per open CUDA ordinal; an ordinal whose read fails is left
    /// out, and its budget shows no figures.
    #[cfg(feature = "cuda")]
    fn read_cuda(devices: &[(DeviceSpec, Device)]) -> BTreeMap<usize, CudaMemory> {
        let mut read = BTreeMap::new();
        for (spec, device) in devices {
            let (DeviceSpec::Cuda(ordinal), Device::Cuda(cuda)) = (spec, device) else {
                continue;
            };
            if read.contains_key(ordinal) {
                continue;
            }
            match cuda.cuda_stream().context().mem_get_info() {
                Ok((free, total)) => {
                    read.insert(
                        *ordinal,
                        CudaMemory {
                            total: total as u64,
                            free: free as u64,
                        },
                    );
                }
                Err(e) => {
                    tracing::debug!(ordinal, error = %e, "status: reading the CUDA memory failed");
                }
            }
        }
        read
    }

    #[cfg(not(feature = "cuda"))]
    fn read_cuda(_devices: &[(DeviceSpec, Device)]) -> BTreeMap<usize, CudaMemory> {
        BTreeMap::new()
    }
}

/// The labels of the `models` whose device `on` accepts.
fn labels_on(models: &[(String, DeviceSpec)], on: impl Fn(&DeviceSpec) -> bool) -> Vec<String> {
    models
        .iter()
        .filter(|(_, device)| on(device))
        .map(|(label, _)| label.clone())
        .collect()
}

/// The host's physical memory: `hw.memsize` on macOS.
#[cfg(target_os = "macos")]
fn physical_memory() -> Option<u64> {
    let mut bytes: u64 = 0;
    let mut size = size_of::<u64>();
    // SAFETY: `hw.memsize` is a 64-bit integer; `bytes` is a writable u64 and
    // `size` its length, which the call updates. The name is NUL-terminated.
    let result = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&raw mut bytes).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (result == 0 && size == size_of::<u64>()).then_some(bytes)
}

/// The host's physical memory: `MemTotal` in `/proc/meminfo` on Linux.
#[cfg(not(target_os = "macos"))]
fn physical_memory() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo.lines().find(|line| line.starts_with("MemTotal:"))?;
    let kib: u64 = line
        .trim_start_matches("MemTotal:")
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .ok()?;
    kib.checked_mul(1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn host(platform: Platform, max_memory: Option<u64>) -> MemoryBudget {
        MemoryBudget {
            platform,
            max_memory,
            ram: Some(32 * GIB),
            footprint: Some(3 * GIB),
            metal: None,
            cuda: BTreeMap::new(),
        }
    }

    fn models(devices: &[(&str, DeviceSpec)]) -> Vec<(String, DeviceSpec)> {
        devices
            .iter()
            .map(|(label, device)| (label.to_string(), *device))
            .collect()
    }

    fn names(budgets: &[BudgetStatus]) -> Vec<&str> {
        budgets.iter().map(|b| b.name.as_str()).collect()
    }

    #[test]
    fn apple_silicon_has_one_unified_budget_of_the_ram_without_a_cap() {
        let host = host(Platform::AppleSilicon, None);
        let budgets = host.statuses(&models(&[
            ("nsfw", DeviceSpec::Cpu),
            ("hash", DeviceSpec::Cpu),
        ]));
        assert_eq!(
            budgets,
            vec![BudgetStatus {
                name: "unified".to_string(),
                limit_bytes: Some(32 * GIB),
                footprint_bytes: Some(3 * GIB),
                metal_bytes: None,
                metal_limit_bytes: None,
                models: vec!["nsfw".to_string(), "hash".to_string()],
            }]
        );
    }

    #[test]
    fn the_unified_budget_is_the_smaller_of_max_memory_and_the_ram() {
        let below = host(Platform::AppleSilicon, Some(8 * GIB));
        assert_eq!(below.statuses(&[])[0].limit_bytes, Some(8 * GIB));
        let above = host(Platform::AppleSilicon, Some(64 * GIB));
        assert_eq!(above.statuses(&[])[0].limit_bytes, Some(32 * GIB));
    }

    #[test]
    fn the_unified_budget_falls_back_to_the_cap_when_the_ram_is_unknown() {
        let mut capped = host(Platform::AppleSilicon, Some(8 * GIB));
        capped.ram = None;
        assert_eq!(capped.statuses(&[])[0].limit_bytes, Some(8 * GIB));
        let mut uncapped = host(Platform::AppleSilicon, None);
        uncapped.ram = None;
        assert_eq!(uncapped.statuses(&[])[0].limit_bytes, None);
    }

    #[test]
    fn the_unified_budget_shows_its_metal_part_against_the_working_set() {
        let mut host = host(Platform::AppleSilicon, None);
        host.metal = Some(MetalMemory {
            allocated: GIB,
            working_set: 21 * GIB,
        });
        let budgets = host.statuses(&models(&[
            ("nsfw", DeviceSpec::Metal(0)),
            ("hash", DeviceSpec::Cpu),
        ]));
        assert_eq!(names(&budgets), ["unified"]);
        assert_eq!(budgets[0].metal_bytes, Some(GIB));
        assert_eq!(budgets[0].metal_limit_bytes, Some(21 * GIB));
        assert_eq!(budgets[0].models, ["nsfw", "hash"]);
    }

    #[test]
    fn the_unified_budget_has_no_metal_part_without_a_model_on_metal() {
        let mut host = host(Platform::AppleSilicon, None);
        host.metal = Some(MetalMemory {
            allocated: GIB,
            working_set: 21 * GIB,
        });
        let budgets = host.statuses(&models(&[("nsfw", DeviceSpec::Cpu)]));
        assert_eq!(budgets[0].metal_bytes, None);
        assert_eq!(budgets[0].metal_limit_bytes, None);
    }

    #[test]
    fn the_cpu_budget_is_max_memory_or_the_ram_when_it_is_zero() {
        let capped = host(Platform::LinuxOrIntelMac, Some(8 * GIB));
        let budgets = capped.statuses(&models(&[("nsfw", DeviceSpec::Cpu)]));
        assert_eq!(
            budgets,
            vec![BudgetStatus {
                name: "cpu".to_string(),
                limit_bytes: Some(8 * GIB),
                footprint_bytes: Some(3 * GIB),
                metal_bytes: None,
                metal_limit_bytes: None,
                models: vec!["nsfw".to_string()],
            }]
        );
        // Not capped by the RAM: the operator's cap is the budget.
        let above = host(Platform::LinuxOrIntelMac, Some(64 * GIB));
        assert_eq!(above.statuses(&[])[0].limit_bytes, Some(64 * GIB));
        let uncapped = host(Platform::LinuxOrIntelMac, None);
        assert_eq!(uncapped.statuses(&[])[0].limit_bytes, Some(32 * GIB));
    }

    #[test]
    fn each_cuda_ordinal_has_a_budget_of_its_total_memory_not_capped_by_max_memory() {
        let mut host = host(Platform::LinuxOrIntelMac, Some(4 * GIB));
        host.cuda.insert(
            0,
            CudaMemory {
                total: 24 * GIB,
                free: 20 * GIB,
            },
        );
        host.cuda.insert(
            1,
            CudaMemory {
                total: 16 * GIB,
                free: 15 * GIB,
            },
        );
        let budgets = host.statuses(&models(&[
            ("ocr", DeviceSpec::Cuda(1)),
            ("nsfw", DeviceSpec::Cuda(0)),
            ("hash", DeviceSpec::Cpu),
            ("tox", DeviceSpec::Cuda(0)),
        ]));
        assert_eq!(names(&budgets), ["cpu", "cuda:0", "cuda:1"]);
        assert_eq!(budgets[0].limit_bytes, Some(4 * GIB));
        assert_eq!(budgets[0].models, ["hash"]);
        assert_eq!(budgets[1].limit_bytes, Some(24 * GIB));
        assert_eq!(budgets[1].footprint_bytes, Some(4 * GIB));
        assert_eq!(budgets[1].models, ["nsfw", "tox"]);
        assert_eq!(budgets[2].limit_bytes, Some(16 * GIB));
        assert_eq!(budgets[2].footprint_bytes, Some(GIB));
        assert_eq!(budgets[2].models, ["ocr"]);
    }

    #[test]
    fn a_cuda_ordinal_whose_memory_was_not_read_shows_no_figures() {
        let host = host(Platform::LinuxOrIntelMac, None);
        let budgets = host.statuses(&models(&[("nsfw", DeviceSpec::Cuda(2))]));
        assert_eq!(names(&budgets), ["cpu", "cuda:2"]);
        assert_eq!(budgets[1].limit_bytes, None);
        assert_eq!(budgets[1].footprint_bytes, None);
        assert_eq!(budgets[1].models, ["nsfw"]);
    }

    #[test]
    fn metal_on_an_intel_mac_has_no_budget() {
        let mut host = host(Platform::LinuxOrIntelMac, None);
        host.metal = Some(MetalMemory {
            allocated: GIB,
            working_set: 2 * GIB,
        });
        let budgets = host.statuses(&models(&[
            ("nsfw", DeviceSpec::Metal(0)),
            ("hash", DeviceSpec::Cpu),
        ]));
        assert_eq!(names(&budgets), ["cpu"]);
        assert_eq!(budgets[0].models, ["hash"]);
        assert_eq!(budgets[0].metal_bytes, None);
    }

    #[test]
    fn a_live_read_finds_the_ram_and_the_footprint_of_this_host() {
        let host = MemoryBudget::read(None, &[(DeviceSpec::Cpu, Device::Cpu)]);
        assert_eq!(host.platform, Platform::current());
        let ram = host.ram.expect("the RAM is read");
        let footprint = host.footprint.expect("the footprint is read");
        assert!(
            footprint > 0 && footprint < ram,
            "footprint {footprint}, RAM {ram}"
        );
        assert_eq!(host.metal, None);
        assert!(host.cuda.is_empty());
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn a_live_read_on_apple_silicon_reads_the_metal_working_set() {
        use apollo_inference::testing::TestDevice;

        let Some(device) = TestDevice::Metal.open("live_metal_budget") else {
            return;
        };
        let host = MemoryBudget::read(None, &[(DeviceSpec::Metal(0), device)]);
        let metal = host.metal.expect("the Metal memory is read");
        let ram = host.ram.expect("the RAM is read");
        assert!(
            metal.working_set > 0 && metal.working_set <= ram,
            "working set {}, RAM {ram}",
            metal.working_set
        );
    }
}

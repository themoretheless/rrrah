//! Live process RSS, GPU VRAM, and managed-budget telemetry for the HUD.

/// Snapshot of host process RSS, GPU memory, and managed byte budgets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ResourceTelemetrySnapshot {
    pub(crate) process_rss_bytes: Option<u64>,
    pub(crate) managed_cpu_used: Option<u64>,
    pub(crate) managed_cpu_peak: Option<u64>,
    pub(crate) managed_cpu_limit: Option<u64>,
    pub(crate) gpu_vram_allocated: Option<u64>,
    pub(crate) gpu_vram_reserved: Option<u64>,
    pub(crate) managed_gpu_used: Option<u64>,
    pub(crate) managed_gpu_peak: Option<u64>,
    pub(crate) managed_gpu_limit: Option<u64>,
}

impl ResourceTelemetrySnapshot {
    pub(crate) fn sample(
        gpu_device: Option<(&wgpu::Device, &str, wgpu::Backend)>,
        cpu_budget: Option<&rrrah_core::MemoryBudget>,
        gpu_budget: Option<&rrrah_core::MemoryBudget>,
    ) -> Self {
        let (gpu_vram_allocated, gpu_vram_reserved) = gpu_device
            .map_or((None, None), |(dev, name, backend)| {
                sample_gpu_vram_bytes(dev, name, backend)
            });
        Self {
            process_rss_bytes: sample_process_rss_bytes(),
            managed_cpu_used: cpu_budget.map(rrrah_core::MemoryBudget::used),
            managed_cpu_peak: cpu_budget.map(rrrah_core::MemoryBudget::peak),
            managed_cpu_limit: cpu_budget.map(rrrah_core::MemoryBudget::limit),
            gpu_vram_allocated,
            gpu_vram_reserved,
            managed_gpu_used: gpu_budget.map(rrrah_core::MemoryBudget::used),
            managed_gpu_peak: gpu_budget.map(rrrah_core::MemoryBudget::peak),
            managed_gpu_limit: gpu_budget.map(rrrah_core::MemoryBudget::limit),
        }
    }

    pub(crate) fn format_card(self) -> (String, String, String, String) {
        let title = "MEMORY / RSS + VRAM".to_owned();
        let headline = match self.process_rss_bytes {
            Some(bytes) => format!("RSS {}", format_mib(bytes)),
            None => "RSS N/A".to_owned(),
        };
        let status = match (self.gpu_vram_allocated, self.gpu_vram_reserved) {
            (Some(alloc), Some(reserved)) if reserved > 0 => {
                format!("VRAM {} / {}", format_mib(alloc), format_mib(reserved))
            }
            (Some(alloc), _) => format!("VRAM {}", format_mib(alloc)),
            (None, _) => "VRAM N/A".to_owned(),
        };
        let cpu = format_budget(
            "CPU",
            self.managed_cpu_used,
            self.managed_cpu_peak,
            self.managed_cpu_limit,
        );
        let gpu = format_budget(
            "GPU",
            self.managed_gpu_used,
            self.managed_gpu_peak,
            self.managed_gpu_limit,
        );
        let description = format!("{headline} / {status} / {cpu} / {gpu}");
        (title, headline, status, description)
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn sample_process_rss_bytes() -> Option<u64> {
    let pid = i32::try_from(std::process::id()).ok()?;
    libproc::proc_pid::pidinfo::<libproc::task_info::TaskInfo>(pid, 0)
        .ok()
        .map(|info| info.pti_resident_size)
}

#[cfg(target_os = "linux")]
pub(crate) fn sample_process_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_linux_vm_rss_bytes(&status)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn sample_process_rss_bytes() -> Option<u64> {
    None
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn parse_linux_vm_rss_bytes(proc_status: &str) -> Option<u64> {
    for line in proc_status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return kb.checked_mul(1024);
        }
    }
    None
}

pub(crate) fn sample_gpu_vram_bytes(
    device: &wgpu::Device,
    adapter_name: &str,
    backend: wgpu::Backend,
) -> (Option<u64>, Option<u64>) {
    #[cfg(target_os = "macos")]
    if backend == wgpu::Backend::Metal {
        if let Some(sample) = sample_metal_vram_bytes(adapter_name) {
            return sample;
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (adapter_name, backend);
    match device.generate_allocator_report() {
        Some(report) => (
            Some(report.total_allocated_bytes),
            Some(report.total_reserved_bytes),
        ),
        None => (None, None),
    }
}

#[cfg(target_os = "macos")]
fn sample_metal_vram_bytes(adapter_name: &str) -> Option<(Option<u64>, Option<u64>)> {
    use objc2_metal::{MTLCopyAllDevices, MTLDevice};
    let devices = MTLCopyAllDevices();
    let matched = devices
        .iter()
        .find(|d| d.name().to_string() == adapter_name)
        .or_else(|| (devices.len() == 1).then(|| devices.objectAtIndex(0)))?;
    let allocated = u64::try_from(matched.currentAllocatedSize()).ok();
    let working_set = Some(matched.recommendedMaxWorkingSetSize());
    Some((allocated, working_set))
}

fn format_mib(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

fn format_budget(label: &str, used: Option<u64>, peak: Option<u64>, limit: Option<u64>) -> String {
    match (used, peak, limit) {
        (Some(used), Some(peak), Some(limit)) => format!(
            "{label} {} / PK {} / CAP {}",
            format_mib(used),
            format_mib(peak),
            format_mib(limit)
        ),
        _ => format!("{label} UNBOUNDED"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_rss_sample_is_nonzero_on_supported_os() {
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            let rss = sample_process_rss_bytes().expect("RSS sample must be available");
            assert!(rss > 0, "process RSS must be positive, got {rss}");
        }
    }

    #[test]
    fn parse_linux_proc_status_vm_rss() {
        let sample = "Name:\trrrah\nVmPeak:\t  200000 kB\nVmRSS:\t   12345 kB\nThreads:\t8\n";
        assert_eq!(parse_linux_vm_rss_bytes(sample), Some(12_345 * 1024));
        assert_eq!(parse_linux_vm_rss_bytes("Name:\trrrah\n"), None);
    }

    #[test]
    fn format_card_includes_rss_vram_and_managed_budgets() {
        let empty = ResourceTelemetrySnapshot::default().format_card();
        assert_eq!(empty.0, "MEMORY / RSS + VRAM");
        assert_eq!(empty.1, "RSS N/A");
        assert_eq!(empty.2, "VRAM N/A");
        assert!(empty.3.contains("CPU UNBOUNDED") && empty.3.contains("GPU UNBOUNDED"));

        let populated = ResourceTelemetrySnapshot {
            process_rss_bytes: Some(142 * 1024 * 1024),
            managed_cpu_used: Some(16 * 1024 * 1024),
            managed_cpu_peak: Some(32 * 1024 * 1024),
            managed_cpu_limit: Some(128 * 1024 * 1024),
            gpu_vram_allocated: Some(48 * 1024 * 1024),
            gpu_vram_reserved: Some(1024 * 1024 * 1024),
            managed_gpu_used: Some(24 * 1024 * 1024),
            managed_gpu_peak: Some(64 * 1024 * 1024),
            managed_gpu_limit: Some(512 * 1024 * 1024),
        }
        .format_card();
        assert_eq!(populated.1, "RSS 142.0 MB");
        assert_eq!(populated.2, "VRAM 48.0 MB / 1024.0 MB");
        assert!(populated.3.contains("CPU 16.0 MB / PK 32.0 MB / CAP 128.0 MB"));
        assert!(populated.3.contains("GPU 24.0 MB / PK 64.0 MB / CAP 512.0 MB"));
    }
}

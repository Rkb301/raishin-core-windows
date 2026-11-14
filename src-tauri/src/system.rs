use crate::{observation::Observation, process};
use serde::Serialize;
use std::{path::Path, time::Duration};
use winreg::{RegKey, enums::HKEY_LOCAL_MACHINE};

#[repr(C)]
#[derive(Default)]
struct FileTime {
    low: u32,
    high: u32,
}
impl FileTime {
    fn ticks(&self) -> u64 {
        (u64::from(self.high) << 32) | u64::from(self.low)
    }
}
#[repr(C)]
#[derive(Default)]
struct Memory {
    length: u32,
    load: u32,
    total: u64,
    available: u64,
    page_total: u64,
    page_available: u64,
    virtual_total: u64,
    virtual_available: u64,
    extended_available: u64,
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    fn GlobalMemoryStatusEx(memory: *mut Memory) -> i32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn GetDiskFreeSpaceExW(
        root: *const u16,
        available: *mut u64,
        total: *mut u64,
        free: *mut u64,
    ) -> i32;
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemInfo {
    pub os: String,
    pub cpu_name: String,
    pub cpu_percent: f64,
    pub ram_used: u64,
    pub ram_total: u64,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuInfo {
    pub name: String,
    pub total: u64,
    pub used: u64,
    pub utilization: f64,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Volume {
    pub mount: String,
    pub total: u64,
    pub available: u64,
}

fn times() -> Result<(u64, u64), String> {
    let (mut idle, mut kernel, mut user) = (
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
    );
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return Err("Windows CPU counters are unavailable".into());
    }
    Ok((idle.ticks(), kernel.ticks().saturating_add(user.ticks())))
}
pub fn cpu_delta(before: (u64, u64), after: (u64, u64)) -> Result<f64, String> {
    let idle = after.0.checked_sub(before.0).ok_or("CPU counters reset")?;
    let total = after
        .1
        .checked_sub(before.1)
        .filter(|n| *n > 0)
        .ok_or("CPU sample interval has no ticks")?;
    if idle > total {
        return Err("CPU counters are inconsistent".into());
    }
    Ok((total - idle) as f64 / total as f64 * 100.0)
}
pub struct SystemCollector {
    previous: Option<(u64, u64)>,
    os: String,
    cpu: String,
}
impl Default for SystemCollector {
    fn default() -> Self {
        let machine = RegKey::predef(HKEY_LOCAL_MACHINE);
        let cpu = machine
            .open_subkey("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0")
            .and_then(|k| k.get_value::<String, _>("ProcessorNameString"))
            .unwrap_or_else(|_| "CPU identity unavailable".into())
            .trim()
            .into();
        let os = machine
            .open_subkey("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion")
            .ok()
            .map(|k| {
                let build = k
                    .get_value::<String, _>("CurrentBuildNumber")
                    .unwrap_or_default();
                let revision = k.get_value::<u32, _>("UBR").ok();
                let display = k
                    .get_value::<String, _>("DisplayVersion")
                    .unwrap_or_default();
                let family = if build.parse::<u32>().unwrap_or(0) >= 22000 {
                    "Windows 11"
                } else {
                    "Windows"
                };
                if build.is_empty() {
                    return "Windows version unavailable".into();
                }
                match revision {
                    Some(revision) => format!("{family} {display} · {build}.{revision}"),
                    None => format!("{family} {display} · build {build} (revision unavailable)"),
                }
            })
            .unwrap_or_else(|| "Windows version unavailable".into());
        Self {
            previous: None,
            os,
            cpu,
        }
    }
}
impl SystemCollector {
    pub fn collect(&mut self) -> Observation<SystemInfo> {
        let result: Result<SystemInfo, String> = (|| {
            if self.previous.is_none() {
                self.previous = Some(times()?);
                std::thread::sleep(Duration::from_millis(200));
            }
            let current = times()?;
            let previous = self.previous.replace(current).ok_or("No CPU baseline")?;
            let cpu_percent = cpu_delta(previous, current)?;
            let mut memory = Memory {
                length: std::mem::size_of::<Memory>() as u32,
                ..Default::default()
            };
            if unsafe { GlobalMemoryStatusEx(&mut memory) } == 0
                || memory.total == 0
                || memory.available > memory.total
            {
                return Err("Windows memory counters are unavailable".into());
            }
            Ok(SystemInfo {
                os: self.os.clone(),
                cpu_name: self.cpu.clone(),
                cpu_percent,
                ram_used: memory.total - memory.available,
                ram_total: memory.total,
            })
        })();
        match result {
            Ok(data) => Observation::ready("Windows GetSystemTimes / GlobalMemoryStatusEx", data),
            Err(error) => Observation::error("unavailable", "Windows system counters", &error),
        }
    }
}
pub fn volumes() -> Observation<Vec<Volume>> {
    let mut volumes = Vec::new();
    let mut failed = Vec::new();
    for drive in ['C', 'D', 'E'] {
        let mount = format!("{drive}:\\");
        let wide: Vec<u16> = mount.encode_utf16().chain(Some(0)).collect();
        if unsafe { GetDriveTypeW(wide.as_ptr()) } != 3 {
            failed.push(format!("{mount} (not an accessible fixed volume)"));
            continue;
        }
        let (mut available, mut total, mut free) = (0, 0, 0);
        if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) } == 0
            || total == 0
            || available > total
        {
            failed.push(mount);
            continue;
        }
        volumes.push(Volume {
            mount,
            total,
            available,
        });
    }
    let mut result = Observation::ready("Windows fixed C:/D:/E: volume capacity", volumes);
    if !failed.is_empty() {
        result.status = "unavailable".into();
        result.error = Some(format!(
            "Capacity unavailable for {}; remaining volumes shown",
            failed.join(", ")
        ));
    }
    if result.data.as_ref().is_none_or(Vec::is_empty) {
        return Observation::error(
            "unavailable",
            "Windows volume capacity",
            "No approved fixed volumes are accessible",
        );
    }
    result
}
pub fn parse_gpu(text: &str) -> Result<GpuInfo, String> {
    let fields: Vec<_> = text.trim().split(',').map(str::trim).collect();
    if fields.len() != 4 || fields[0].is_empty() || fields[0].len() > 256 {
        return Err("Malformed NVIDIA response".into());
    }
    let total = fields[1]
        .parse::<u64>()
        .map_err(|_| "NVIDIA VRAM total unavailable")?
        .checked_mul(1024 * 1024)
        .ok_or("Invalid NVIDIA total")?;
    let used = fields[2]
        .parse::<u64>()
        .map_err(|_| "NVIDIA VRAM usage unavailable")?
        .checked_mul(1024 * 1024)
        .ok_or("Invalid NVIDIA usage")?;
    let utilization = fields[3]
        .parse::<f64>()
        .map_err(|_| "NVIDIA utilization unavailable")?;
    if total == 0
        || used > total
        || !utilization.is_finite()
        || !(0.0..=100.0).contains(&utilization)
    {
        return Err("NVIDIA counters are inconsistent".into());
    }
    Ok(GpuInfo {
        name: fields[0].into(),
        total,
        used,
        utilization,
    })
}
pub fn gpu() -> Observation<GpuInfo> {
    let result = process::run(
        Path::new("C:\\Windows\\System32\\nvidia-smi.exe"),
        &[
            "--id=0",
            "--query-gpu=name,memory.total,memory.used,utilization.gpu",
            "--format=csv,noheader,nounits",
        ],
        Duration::from_secs(2),
        4096,
    )
    .and_then(|o| {
        if o.success {
            parse_gpu(&String::from_utf8_lossy(&o.stdout))
        } else {
            Err("NVIDIA device query failed; GPU may be unavailable".into())
        }
    });
    match result {
        Ok(data) => Observation::ready("NVIDIA nvidia-smi / adapter 0", data),
        Err(error) => Observation::error("unavailable", "NVIDIA nvidia-smi", &error),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counter_errors_never_become_zero() {
        assert!(cpu_delta((10, 20), (10, 20)).is_err());
        assert!(cpu_delta((10, 20), (5, 30)).is_err());
        assert_eq!(cpu_delta((10, 20), (20, 40)).unwrap(), 50.0);
    }
    #[test]
    fn rejects_invalid_gpu_metadata() {
        for s in [
            "GPU,8,9,2",
            "GPU,8192,100,NaN",
            "GPU,N/A,10,4",
            "GPU,8192,20,101",
        ] {
            assert!(parse_gpu(s).is_err());
        }
        assert_eq!(
            parse_gpu("RTX, 8192, 100, 12").unwrap().used,
            100 * 1024 * 1024
        );
    }
}

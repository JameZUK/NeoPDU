//! About NeoPDU (`GET /about`, the UI's About dialog): this build, the parts the firmware is made of with their
//! versions, the hardware, and where pxd runs from.
//!
//! pxd's own build comes from build.rs. The rest is read from the running system once, when first asked:
//! - the kernel from /proc/version;
//! - U-Boot's version string from its flash partition, through the read-only device (`/dev/mtdNro`);
//! - BusyBox and Dropbear by asking them (`busybox`, `dropbear -V`; both just print and exit);
//! - the board, processor, memory and flash from /proc.
//!
//! The simulator shows a sample taken from a DPCR8A-16 running NeoPDU on 2026-12-07 instead.
use serde_json::{Value, json};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

pub const NAME: &str = "NeoPDU";
pub const SUMMARY: &str = "Replacement firmware for the Raritan Dominion PX";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The project's home.
pub const AUTHOR_URL: &str = "https://github.com/JameZUK/NeoPDU";

pub struct About {
    sim: bool,
    system: OnceLock<System>,
}

impl About {
    pub fn device() -> About {
        About {
            sim: false,
            system: OnceLock::new(),
        }
    }

    pub fn sim() -> About {
        About {
            sim: true,
            system: OnceLock::new(),
        }
    }

    pub fn json(&self) -> Value {
        let s = self.system.get_or_init(|| {
            if self.sim {
                System::sample()
            } else {
                System::read()
            }
        });
        json!({
            "name": NAME,
            "summary": SUMMARY,
            "version": VERSION,
            "commit": non_empty(env!("PXD_COMMIT")),
            "commit_time": env!("PXD_COMMIT_TIME").parse::<u64>().ok(),
            "modified": match env!("PXD_MODIFIED") { "1" => Some(true), "0" => Some(false), _ => None },
            "author": env!("CARGO_PKG_AUTHORS"),
            "author_url": AUTHOR_URL,
            "license": env!("CARGO_PKG_LICENSE"),
            "components": components(s),
            "hardware": {
                "board": s.board,
                "cpu": s.cpu,
                "bogomips": s.bogomips,
                "memory_kb": s.memory_kb,
                "flash_kb": s.flash_kb,
            },
            "install": {
                "pxd": s.exe,
                "pxd_written": s.exe_written,
                "kernel_image_written": s.kernel_written,
            },
            "simulated": self.sim,
        })
    }
}

fn non_empty(s: &str) -> Option<&str> {
    (!s.is_empty()).then_some(s)
}

/// A library pxd is built with, and its version, from build.rs's list.
fn crate_version(name: &str) -> Option<&'static str> {
    env!("PXD_CRATES")
        .split(',')
        .find_map(|c| c.strip_prefix(name)?.strip_prefix(' '))
}

fn components(s: &System) -> Vec<Value> {
    let c = |name: &str, version: Option<String>, about: String, license: &str| json!({"name": name, "version": version, "about": about, "license": license});
    let (libc, libc_version) = env!("PXD_LIBC")
        .split_once(' ')
        .unwrap_or((env!("PXD_LIBC"), ""));
    let k = s.kernel.as_ref();
    vec![
        c(
            "pxd",
            Some(VERSION.into()),
            "NeoPDU's daemon: the outlets and meters, the web server and REST API, MQTT, the front panel and the beeper".into(),
            env!("CARGO_PKG_LICENSE"),
        ),
        c(
            "rustls",
            crate_version("rustls").map(String::from),
            match crate_version("rustls-rustcrypto") {
                Some(v) => format!("HTTPS (TLS 1.2 and 1.3), with RustCrypto's algorithms (rustls-rustcrypto {v})"),
                None => "HTTPS (TLS 1.2 and 1.3)".into(),
            },
            "Apache-2.0 OR ISC OR MIT",
        ),
        c(
            "argon2",
            crate_version("argon2").map(String::from),
            "Password hashing (Argon2id)".into(),
            "MIT OR Apache-2.0",
        ),
        c(
            "Rust",
            env!("PXD_RUSTC").split_whitespace().next().map(String::from),
            format!("The compiler pxd was built with, for {}", env!("PXD_TARGET")),
            "MIT OR Apache-2.0",
        ),
        c(
            libc,
            non_empty(libc_version).map(String::from),
            "The C library (built into pxd and the system's programs)".into(),
            "LGPL-2.1",
        ),
        c(
            "Linux",
            k.map(|k| k.release.clone()),
            match k.and_then(|k| k.build.as_deref()) {
                Some(b) => format!("The kernel: build {b}"),
                None => "The kernel".into(),
            },
            "GPL-2.0",
        ),
        c(
            "BusyBox",
            s.busybox.clone(),
            "The shell and tools, the DHCP and NTP clients".into(),
            "GPL-2.0",
        ),
        c(
            "Dropbear",
            s.dropbear.clone(),
            "The SSH server".into(),
            "MIT",
        ),
        c(
            "Buildroot",
            k.and_then(|k| k.buildroot.clone()),
            match k.and_then(|k| k.gcc.as_deref()) {
                Some(g) => format!("Built the toolchain (GCC {g}), BusyBox and Dropbear"),
                None => "Built the toolchain, BusyBox and Dropbear".into(),
            },
            "GPL-2.0",
        ),
        c(
            "U-Boot",
            s.uboot.as_ref().map(|u| u.version.clone()),
            match s.uboot.as_ref() {
                Some(Uboot { built: Some(b), kira: Some(v), .. }) => {
                    format!("The bootloader: Raritan's, unchanged (boot version {v}, built {b})")
                }
                _ => "The bootloader: Raritan's, unchanged".into(),
            },
            "GPL-2.0",
        ),
    ]
}

#[derive(Default)]
struct System {
    kernel: Option<Kernel>,
    uboot: Option<Uboot>,
    busybox: Option<String>,
    dropbear: Option<String>,
    board: Option<String>,
    cpu: Option<String>,
    bogomips: Option<f64>,
    memory_kb: Option<u64>,
    flash_kb: Option<u64>,
    /// pxd's own path (`/flash/pxd/pxd`: a kept update; `/flash/system/pxd`: the system image's), and when
    /// that file was written.
    exe: Option<String>,
    exe_written: Option<u64>,
    /// When /flash/uImage (the kernel image; with pxd and the UI built in until 2026-12-07) was written.
    kernel_written: Option<u64>,
}

#[derive(Debug, PartialEq)]
struct Kernel {
    release: String,
    /// Build number, options and date: "#6 PREEMPT Mon Dec 7 11:16:19 UTC 2026".
    build: Option<String>,
    buildroot: Option<String>,
    gcc: Option<String>,
}

#[derive(Debug, PartialEq)]
struct Uboot {
    version: String,
    built: Option<String>,
    /// Raritan's own boot-loader version (KIRA_BOOT_VERSION).
    kira: Option<String>,
}

impl System {
    fn read() -> System {
        let file = |p: &str| std::fs::read_to_string(p).ok();
        let cpuinfo = file("/proc/cpuinfo").unwrap_or_default();
        let mtd = file("/proc/mtd").unwrap_or_default();
        let exe = std::env::current_exe().ok();
        System {
            kernel: file("/proc/version").and_then(|v| kernel(&v)),
            uboot: uboot_device(&mtd).and_then(|d| {
                // The partition is 256 KB; its version string is near the start.
                let mut buf = Vec::new();
                use std::io::Read;
                std::fs::File::open(d)
                    .ok()?
                    .take(256 * 1024)
                    .read_to_end(&mut buf)
                    .ok()?;
                uboot(&buf)
            }),
            busybox: output("/bin/busybox", &[]).and_then(|o| word_after(&o, "BusyBox v")),
            dropbear: output("/usr/sbin/dropbear", &["-V"])
                .and_then(|o| word_after(&o, "Dropbear v")),
            board: file("/proc/device-tree/model")
                .map(|m| m.trim_end_matches('\0').trim().to_string()),
            cpu: field(&cpuinfo, "model name").or_else(|| field(&cpuinfo, "Processor")),
            bogomips: field(&cpuinfo, "BogoMIPS").and_then(|b| b.parse().ok()),
            memory_kb: file("/proc/meminfo").and_then(|m| {
                field(&m, "MemTotal")?
                    .trim_end_matches("kB")
                    .trim()
                    .parse()
                    .ok()
            }),
            flash_kb: flash_kb(&mtd),
            exe_written: exe.as_deref().and_then(written),
            exe: exe.map(|e| e.display().to_string()),
            kernel_written: written(std::path::Path::new("/flash/uImage")),
        }
    }

    /// A DPCR8A-16 running NeoPDU, 2026-12-07.
    fn sample() -> System {
        System {
            kernel: kernel(
                "Linux version 6.18.67 (px@build) (arm-buildroot-linux-uclibcgnueabi-gcc.br_real (Buildroot 2021.11) 10.3.0, GNU ld (GNU Binutils) 2.36.1) #6 PREEMPT Mon Dec  7 11:16:19 UTC 2026\n",
            ),
            uboot: uboot(
                b"\0U-Boot 1.3.0-rc2 (Feb  3 2015 - 10:33:51)\0KIRA_BOOT_VERSION 1.5.0 netmask\0",
            ),
            busybox: Some("1.34.1".into()),
            dropbear: Some("2020.81".into()),
            board: Some("Raritan Dominion PX (KIRA100)".into()),
            cpu: Some("FA526 rev 1 (v4l)".into()),
            bogomips: Some(101.37),
            memory_kb: Some(27260),
            flash_kb: Some(8192),
            exe: Some("/flash/pxd/pxd".into()),
            exe_written: Some(1796644791),
            kernel_written: Some(1796642728),
        }
    }
}

/// A program's output (stdout and stderr together), whatever its exit status.
fn output(cmd: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    Some(format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    ))
}

/// The word after `prefix`: "BusyBox v1.34.1 (2026-...)" gives "1.34.1".
fn word_after(text: &str, prefix: &str) -> Option<String> {
    let rest = &text[text.find(prefix)? + prefix.len()..];
    let w = rest.split_whitespace().next()?;
    Some(w.trim_end_matches([',', '.']).to_string()).filter(|w| !w.is_empty())
}

/// A "name : value" line's value (/proc/cpuinfo, /proc/meminfo).
fn field(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == name).then(|| v.trim().to_string())
    })
}

/// The running kernel in short, "6.18.67 #8" (release and build number), from /proc/version: the
/// Firmware page's. (/proc/sys isn't in NeoPDU's kernel.)
pub fn kernel_short() -> Option<String> {
    kernel_short_of(&std::fs::read_to_string("/proc/version").ok()?)
}

fn kernel_short_of(v: &str) -> Option<String> {
    let k = kernel(v)?;
    let n = k
        .build
        .as_deref()
        .and_then(|b| b.split_whitespace().next())
        .filter(|n| n.starts_with('#'));
    Some(match n {
        Some(n) => format!("{} {n}", k.release),
        None => k.release,
    })
}

/// "Linux version 6.18.67 (user@host) (gcc (Buildroot 2021.11) 10.3.0, GNU ld ...) #6 PREEMPT <date>".
fn kernel(v: &str) -> Option<Kernel> {
    let v = v.trim();
    let release = v
        .strip_prefix("Linux version ")?
        .split_whitespace()
        .next()?
        .to_string();
    let build = v
        .rfind(") #")
        .map(|i| v[i + 2..].split_whitespace().collect::<Vec<_>>().join(" "));
    let buildroot = v.find("(Buildroot ").and_then(|i| {
        let rest = &v[i + "(Buildroot ".len()..];
        Some(rest[..rest.find(')')?].to_string())
    });
    let gcc = buildroot.as_ref().and_then(|b| {
        let pat = format!("(Buildroot {b}) ");
        let after = &v[v.find(&pat)? + pat.len()..];
        after.split([',', ' ']).next().map(String::from)
    });
    Some(Kernel {
        release,
        build,
        buildroot,
        gcc,
    })
}

/// The read-only device of the partition named "u-boot" (/proc/mtd: `mtd0: 00040000 00020000 "u-boot"`).
fn uboot_device(mtd: &str) -> Option<String> {
    mtd.lines().find_map(|l| {
        let (dev, rest) = l.split_once(':')?;
        rest.trim_end()
            .ends_with("\"u-boot\"")
            .then(|| format!("/dev/{dev}ro"))
    })
}

/// The whole flash: the partitions' sizes added up, in KB.
fn flash_kb(mtd: &str) -> Option<u64> {
    let sizes: Vec<u64> = mtd
        .lines()
        .filter(|l| l.starts_with("mtd"))
        .filter_map(|l| u64::from_str_radix(l.split_whitespace().nth(1)?, 16).ok())
        .collect();
    (!sizes.is_empty()).then(|| sizes.iter().sum::<u64>() / 1024)
}

/// U-Boot's version string in its image: "U-Boot 1.3.0-rc2 (Feb  3 2015 - 10:33:51)", and Raritan's
/// "KIRA_BOOT_VERSION 1.5.0".
fn uboot(image: &[u8]) -> Option<Uboot> {
    let text = |at: usize| -> String {
        let s: Vec<u8> = image[at..]
            .iter()
            .take_while(|&&b| (0x20..0x7f).contains(&b))
            .copied()
            .collect();
        String::from_utf8_lossy(&s).into_owned()
    };
    let after = |prefix: &[u8]| -> Option<String> {
        (0..image.len().saturating_sub(prefix.len()))
            .filter(|&i| image[i..].starts_with(prefix))
            .map(|i| text(i + prefix.len()))
            .find(|t| t.starts_with(|c: char| c.is_ascii_digit()))
    };
    let s = after(b"U-Boot ")?;
    let (version, built) = match s.split_once(" (") {
        Some((v, b)) => (
            v.to_string(),
            Some(
                b.trim_end_matches(')')
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
        ),
        None => (s.trim().to_string(), None),
    };
    let kira =
        after(b"KIRA_BOOT_VERSION ").and_then(|t| t.split_whitespace().next().map(String::from));
    Some(Uboot {
        version,
        built,
        kira,
    })
}

/// When a file was last written (seconds since 1970).
fn written(p: &std::path::Path) -> Option<u64> {
    let t = std::fs::metadata(p).ok()?.modified().ok()?;
    t.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernel_from_proc_version() {
        let k = kernel("Linux version 6.18.67 (px@build) (arm-buildroot-linux-uclibcgnueabi-gcc.br_real (Buildroot 2021.11) 10.3.0, GNU ld (GNU Binutils) 2.36.1) #6 PREEMPT Mon Dec  7 11:16:19 UTC 2026\n").unwrap();
        assert_eq!(
            k,
            Kernel {
                release: "6.18.67".into(),
                build: Some("#6 PREEMPT Mon Dec 7 11:16:19 UTC 2026".into()),
                buildroot: Some("2021.11".into()),
                gcc: Some("10.3.0".into()),
            }
        );
        let k = kernel("Linux version 6.1.0 (x@y) (gcc 12) #1 SMP Fri Jan 1 00:00:00 UTC 2026")
            .unwrap();
        assert_eq!((k.buildroot, k.gcc), (None, None));
        assert!(kernel("garbage").is_none());
        assert_eq!(
            kernel_short_of("Linux version 6.18.67 (px@build) (gcc (Buildroot 2021.11) 10.3.0) #8 PREEMPT Mon Dec  7 14:39:03 UTC 2026").as_deref(),
            Some("6.18.67 #8")
        );
        assert_eq!(
            kernel_short_of("Linux version 6.1.0 (x@y) (gcc 12)").as_deref(),
            Some("6.1.0")
        );
    }

    #[test]
    fn u_boot_from_its_partition() {
        // As in a DPCR8A-16's boot partition: a format string first, then the real values.
        let mut img = vec![0xffu8; 64];
        img.extend_from_slice(b"KIRA_BOOT_VERSION   0x%08X  \0..U-Boot \0");
        img.extend_from_slice(b"\x01\x02U-Boot 1.3.0-rc2 (Feb  3 2015 - 10:33:51)\0\xff");
        img.extend_from_slice(b"KIRA_BOOT_VERSION 1.5.0 netmask\0");
        assert_eq!(
            uboot(&img),
            Some(Uboot {
                version: "1.3.0-rc2".into(),
                built: Some("Feb 3 2015 - 10:33:51".into()),
                kira: Some("1.5.0".into()),
            })
        );
        assert_eq!(uboot(b"nothing here"), None);
    }

    #[test]
    fn proc_files() {
        let mtd = "dev:    size   erasesize  name\nmtd0: 00040000 00020000 \"u-boot\"\nmtd1: 007c0000 00020000 \"root\"\n";
        assert_eq!(uboot_device(mtd).as_deref(), Some("/dev/mtd0ro"));
        assert_eq!(flash_kb(mtd), Some(8192));
        let cpu = "processor\t: 0\nmodel name\t: FA526 rev 1 (v4l)\nBogoMIPS\t: 101.37\n";
        assert_eq!(
            field(cpu, "model name").as_deref(),
            Some("FA526 rev 1 (v4l)")
        );
        assert_eq!(field(cpu, "BogoMIPS").as_deref(), Some("101.37"));
        assert_eq!(
            word_after(
                "BusyBox v1.34.1 (2026-12-06 13:59:47 UTC) multi-call binary.",
                "BusyBox v"
            )
            .as_deref(),
            Some("1.34.1")
        );
        assert_eq!(
            word_after("Dropbear v2020.81\n", "Dropbear v").as_deref(),
            Some("2020.81")
        );
    }

    #[test]
    fn the_whole_answer() {
        let a = About::sim().json();
        assert_eq!(a["name"], "NeoPDU");
        assert_eq!(a["version"], VERSION);
        assert_eq!(a["author"], "JameZUK");
        assert!(
            a["author_url"]
                .as_str()
                .unwrap()
                .starts_with("https://github.com/")
        );
        assert_eq!(a["simulated"], true);
        let names: Vec<&str> = a["components"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        for n in [
            "pxd", "rustls", "Rust", "Linux", "BusyBox", "Dropbear", "U-Boot",
        ] {
            assert!(names.contains(&n), "{n} in {names:?}");
        }
        let v = |n: &str| {
            a["components"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["name"] == n)
                .unwrap()["version"]
                .clone()
        };
        assert_eq!(v("Linux"), "6.18.67");
        assert_eq!(v("U-Boot"), "1.3.0-rc2");
        assert!(v("rustls").as_str().unwrap().starts_with("0.23."));
        assert_eq!(a["hardware"]["flash_kb"], 8192);
    }
}

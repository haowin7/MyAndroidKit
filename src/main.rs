#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod download_mode;
mod eub_mode;

use download_mode::{DownloadModeReport, DownloadPort};
use eub_mode::{EubDevice, EubStage};
use eframe::egui;
use futures_util::{stream, StreamExt};
use mtp_rs::mtp::{ByteRange, MtpDevice, NewObjectInfo, ObjectHandle, Storage};
use rfd::FileDialog;
use std::env;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};
use zip::ZipArchive;

const PLATFORM_TOOLS_URL: &str =
    "https://dl.google.com/android/repository/platform-tools-latest-windows.zip";
const MAX_PLATFORM_TOOLS_DOWNLOAD: u64 = 64 * 1024 * 1024;
const PLATFORM_TOOLS_FILES: &[&str] = &[
    "adb.exe",
    "fastboot.exe",
    "AdbWinApi.dll",
    "AdbWinUsbApi.dll",
];
const SCRCPY_BUNDLE: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/scrcpy-win64.zip"));
const MAX_EMBEDDED_SCRCPY: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Device {
    serial: String,
    state: String,
    model: String,
    android: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct SystemMonitor {
    serial: String,
    manufacturer: String,
    model: String,
    device: String,
    soc: String,
    board: String,
    android: String,
    security_patch: String,
    abi: String,
    kernel: String,
    cpu_cores: String,
    cpu_percent: Option<f32>,
    ram_total: u64,
    ram_available: u64,
    storage_total: u64,
    storage_available: u64,
    battery_level: String,
    battery_temperature: String,
    battery_status: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Devices,
    Monitor,
    Debloat,
    Files,
    Diagnostics,
    Tweaks,
    Mtp,
    Advanced,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Language {
    #[default]
    Vietnamese,
    English,
}

impl Language {
    fn text(self, vietnamese: &'static str, english: &'static str) -> &'static str {
        match self {
            Self::Vietnamese => vietnamese,
            Self::English => english,
        }
    }

    fn label(self) -> &'static str {
        self.text("Tiếng Việt", "English")
    }
}

#[derive(Clone, Debug)]
struct MtpDeviceOption {
    location_id: u64,
    vendor_id: u16,
    product_id: u16,
    label: String,
}

#[derive(Clone, Debug)]
struct MtpStorageOption {
    index: usize,
    label: String,
    total_capacity: u64,
    free_space: u64,
    is_writable: bool,
}

#[derive(Clone, Debug)]
struct MtpEntry {
    name: String,
    is_folder: bool,
    size: u64,
}

#[derive(Clone, Debug, Default)]
struct MtpDeviceDetails {
    manufacturer: String,
    model: String,
    device_version: String,
    serial_number: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RebootMode {
    Normal,
    Download,
    Bootloader,
    Fastbootd,
    Recovery,
    Edl,
}

impl RebootMode {
    fn label(self, language: Language) -> &'static str {
        match self {
            Self::Normal => language.text("khởi động lại máy", "reboot normally"),
            Self::Download => language.text("Download mode", "Download mode"),
            Self::Bootloader => language.text("Bootloader", "Bootloader"),
            Self::Fastbootd => language.text("FastbootD", "FastbootD"),
            Self::Recovery => language.text("Recovery", "Recovery"),
            Self::Edl => language.text("EDL", "EDL"),
        }
    }

    fn adb_argument(self) -> Option<&'static str> {
        match self {
            Self::Normal => None,
            Self::Download => Some("download"),
            Self::Bootloader => Some("bootloader"),
            Self::Fastbootd => Some("fastboot"),
            Self::Recovery => Some("recovery"),
            Self::Edl => Some("edl"),
        }
    }

    fn warning(self, language: Language) -> &'static str {
        match self {
            Self::Normal => "",
            Self::Download => language.text(
                "Máy sẽ rời Android; cách vào/thoát Download mode tùy hãng và mẫu máy.",
                "The device will leave Android; entering or exiting Download mode depends on the model.",
            ),
            Self::Bootloader => language.text(
                "Máy sẽ khởi động vào bootloader. Lệnh này không mở khóa hoặc ghi dữ liệu.",
                "The device will reboot to the bootloader. This does not unlock or write data.",
            ),
            Self::Fastbootd => language.text(
                "FastbootD chỉ có trên một số thiết bị/phiên bản Android; lệnh này không flash phân vùng.",
                "FastbootD is only available on some devices/Android versions; this does not flash partitions.",
            ),
            Self::Recovery => language.text(
                "Máy sẽ vào recovery; thao tác trong recovery có thể xóa dữ liệu nếu chọn nhầm.",
                "The device will enter recovery; actions there can erase data if selected accidentally.",
            ),
            Self::Edl => language.text(
                "EDL chủ yếu dành cho một số thiết bị Qualcomm. Có thể không được hỗ trợ; thoát khỏi EDL có thể cần công cụ hoặc dịch vụ của hãng.",
                "EDL is for some Qualcomm devices and may not be supported; leaving EDL may require manufacturer tools or service.",
            ),
        }
    }
}

#[derive(Clone)]
enum PendingAction {
    DisablePackage { serial: String, package: String },
    UninstallPackage { serial: String, package: String },
    SetAnimations { serial: String, value: &'static str },
    Reboot { serial: String, mode: RebootMode },
    SoftReboot { serial: String },
    FastbootReboot { serial: String, target: String },
    FastbootSetSlot { serial: String, slot: String },
    FastbootErase { serial: String, partition: String },
    FastbootFlash { serial: String, partition: String, path: PathBuf },
    AdbSideload { serial: String, path: PathBuf },
    ExitDownloadMode { port_name: String },
    ForceEubMode { port_name: String },
}

enum TaskOutput {
    Devices(Vec<Device>),
    Packages(Vec<String>),
    SystemMonitor(SystemMonitor),
    Action(String),
    Scrcpy(String),
    ScreenFrame(Vec<u8>),
    PackageUninstalled {
        package: String,
        output: String,
    },
    Fastboot(String),
    Root(String),
    PlatformTools(String),
    MtpDevices(Vec<MtpDeviceOption>),
    MtpConnected {
        device_info: MtpDeviceDetails,
        storages: Vec<MtpStorageOption>,
        entries: Vec<MtpEntry>,
    },
    MtpEntries {
        path: Vec<String>,
        entries: Vec<MtpEntry>,
    },
    MtpAction(String),
    DownloadPorts(Vec<DownloadPort>),
    DownloadReport(DownloadModeReport),
    EubDevices(Vec<EubDevice>),
    EubResult(String),
}

struct TaskCompletion {
    label: String,
    result: Result<TaskOutput, String>,
}

struct DroidDeskApp {
    tab: Tab,
    language: Language,
    devices: Vec<Device>,
    selected_serial: Option<String>,
    system_monitor: Option<SystemMonitor>,
    monitor_requested_serial: Option<String>,
    monitor_last_requested: Option<Instant>,
    packages: Vec<String>,
    selected_package: Option<String>,
    show_system_packages: bool,
    local_file: Option<PathBuf>,
    remote_path: String,
    status: String,
    status_is_error: bool,
    busy: bool,
    last_output: String,
    fastboot_output: String,
    fastboot_partition: String,
    fastboot_slot: String,
    fastboot_flash_file: Option<PathBuf>,
    root_output: String,
    mtp_devices: Vec<MtpDeviceOption>,
    selected_mtp_device: Option<usize>,
    mtp_device_info: Option<MtpDeviceDetails>,
    mtp_storages: Vec<MtpStorageOption>,
    selected_mtp_storage: Option<usize>,
    mtp_path: Vec<String>,
    mtp_entries: Vec<MtpEntry>,
    selected_mtp_entry: Option<String>,
    download_ports: Vec<DownloadPort>,
    selected_download_port: Option<usize>,
    download_report: Option<DownloadModeReport>,
    eub_devices: Vec<EubDevice>,
    selected_eub_device: Option<usize>,
    eub_stages: Vec<EubStage>,
    eub_stage_name: String,
    eub_load_addr: String,
    eub_output: String,
    adb_available: bool,
    scrcpy_available: bool,
    scrcpy_fullscreen: bool,
    scrcpy_always_on_top: bool,
    scrcpy_turn_screen_off: bool,
    scrcpy_max_size: String,
    scrcpy_bitrate: String,
    scrcpy_max_fps: String,
    screen_mirror_active: bool,
    screen_mirror_frame: Option<Vec<u8>>,
    screen_mirror_size: [usize; 2],
    screen_mirror_last_refresh: Option<Instant>,
    screen_mirror_key_text: String,
    pending_action: Option<PendingAction>,
    sender: Sender<TaskCompletion>,
    receiver: Receiver<TaskCompletion>,
}

impl DroidDeskApp {
    fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            tab: Tab::Devices,
            language: Language::default(),
            devices: Vec::new(),
            selected_serial: None,
            system_monitor: None,
            monitor_requested_serial: None,
            monitor_last_requested: None,
            packages: Vec::new(),
            selected_package: None,
            show_system_packages: false,
            local_file: None,
            remote_path: "/sdcard/Download/".to_owned(),
            status: Language::default().text("Sẵn sàng", "Ready").to_owned(),
            status_is_error: false,
            busy: false,
            last_output: String::new(),
            fastboot_output: String::new(),
            fastboot_partition: "recovery".to_owned(),
            fastboot_slot: "a".to_owned(),
            fastboot_flash_file: None,
            root_output: String::new(),
            mtp_devices: Vec::new(),
            selected_mtp_device: None,
            mtp_device_info: None,
            mtp_storages: Vec::new(),
            selected_mtp_storage: None,
            mtp_path: Vec::new(),
            mtp_entries: Vec::new(),
            selected_mtp_entry: None,
            download_ports: Vec::new(),
            selected_download_port: None,
            download_report: None,
            eub_devices: Vec::new(),
            selected_eub_device: None,
            eub_stages: Vec::new(),
            eub_stage_name: "BL1".to_owned(),
            eub_load_addr: "0x02021800".to_owned(),
            eub_output: String::new(),
            adb_available: resolve_tool("adb").is_ok(),
            scrcpy_available: install_scrcpy().is_ok(),
            scrcpy_fullscreen: false,
            scrcpy_always_on_top: false,
            scrcpy_turn_screen_off: false,
            scrcpy_max_size: "1024".to_owned(),
            scrcpy_bitrate: "8".to_owned(),
            scrcpy_max_fps: "60".to_owned(),
            screen_mirror_active: false,
            screen_mirror_frame: None,
            screen_mirror_size: [0, 0],
            screen_mirror_last_refresh: None,
            screen_mirror_key_text: String::new(),
            pending_action: None,
            sender,
            receiver,
        }
    }

    fn start_task<F>(&mut self, label: &str, work: F)
    where
        F: FnOnce() -> Result<TaskOutput, String> + Send + 'static,
    {
        if self.busy {
            return;
        }
        self.busy = true;
        let label = translated_task_label(self.language, label);
        self.status = format!(
            "{} {label}...",
            self.language.text("Đang thực hiện:", "Working:")
        );
        self.status_is_error = false;
        let sender = self.sender.clone();
        thread::spawn(move || {
            let result = work();
            let _ = sender.send(TaskCompletion { label, result });
        });
    }

    fn completed_status(&self, label: &str) -> String {
        format!("{} {label}", self.language.text("Hoàn tất:", "Completed:"))
    }

    fn collect_task_result(&mut self) {
        loop {
            match self.receiver.try_recv() {
                Ok(completion) => {
                    self.busy = false;
                    let completed_status = self.completed_status(&completion.label);
                    match completion.result {
                        Ok(TaskOutput::Devices(devices)) => {
                            let previous = self.selected_serial.clone();
                            self.devices = devices;
                            self.selected_serial = previous
                                .filter(|serial| {
                                    self.devices.iter().any(|device| {
                                        device.serial == *serial && device.state == "device"
                                    })
                                })
                                .or_else(|| {
                                    self.devices
                                        .iter()
                                        .find(|device| device.state == "device")
                                        .map(|device| device.serial.clone())
                                });
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::Packages(packages)) => {
                            self.packages = packages;
                            self.selected_package = None;
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::SystemMonitor(monitor)) => {
                            self.system_monitor = Some(monitor);
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::Action(output)) => {
                            self.last_output = output;
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::Scrcpy(path)) => {
                            self.scrcpy_available = true;
                            self.last_output = format!(
                                "{}: {path}",
                                self.language.text("Đã cài scrcpy tại", "scrcpy installed at")
                            );
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::ScreenFrame(frame)) => {
                            self.screen_mirror_frame = Some(frame);
                            self.screen_mirror_last_refresh = Some(Instant::now());
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::PackageUninstalled { package, output }) => {
                            self.packages.retain(|installed| installed != &package);
                            self.selected_package = Some(package);
                            self.last_output = output;
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::Fastboot(output)) => {
                            self.fastboot_output = output;
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::Root(output)) => {
                            self.root_output = output;
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::PlatformTools(path)) => {
                            self.adb_available = true;
                            self.last_output = format!(
                                "{}: {path}",
                                self.language.text(
                                    "Đã cài Platform Tools tại",
                                    "Platform Tools installed at"
                                )
                            );
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                            self.refresh_devices();
                        }
                        Ok(TaskOutput::MtpDevices(devices)) => {
                            self.mtp_devices = devices;
                            self.selected_mtp_device = (!self.mtp_devices.is_empty()).then_some(0);
                            self.mtp_storages.clear();
                            self.selected_mtp_storage = None;
                            self.mtp_path.clear();
                            self.mtp_entries.clear();
                            self.selected_mtp_entry = None;
                            self.mtp_device_info = None;
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::MtpConnected {
                            device_info,
                            storages,
                            entries,
                        }) => {
                            self.mtp_device_info = Some(device_info);
                            self.mtp_storages = storages;
                            self.selected_mtp_storage =
                                (!self.mtp_storages.is_empty()).then_some(0);
                            self.mtp_path.clear();
                            self.mtp_entries = entries;
                            self.selected_mtp_entry = None;
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::MtpEntries { path, entries }) => {
                            self.mtp_path = path;
                            self.mtp_entries = entries;
                            self.selected_mtp_entry = None;
                            self.status = completed_status.clone();
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::MtpAction(message)) => {
                            self.status = message;
                            self.status_is_error = false;
                            if let (Some(location_id), Some(storage_index)) = (
                                self.selected_mtp_device
                                    .and_then(|index| self.mtp_devices.get(index))
                                    .map(|device| device.location_id),
                                self.selected_mtp_storage,
                            ) {
                                self.refresh_mtp_folder(
                                    location_id,
                                    storage_index,
                                    self.mtp_path.clone(),
                                );
                            }
                        }
                        Ok(TaskOutput::DownloadPorts(ports)) => {
                            self.download_ports = ports;
                            self.selected_download_port =
                                (!self.download_ports.is_empty()).then_some(0);
                            self.download_report = None;
                            self.status = if self.download_ports.is_empty() {
                                self.language
                                    .text(
                                        "Không tìm thấy cổng COM USB Samsung.",
                                        "No Samsung USB COM port found.",
                                    )
                                    .to_owned()
                            } else {
                                completed_status.clone()
                            };
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::DownloadReport(report)) => {
                            self.download_report = Some(report);
                            self.status = completed_status;
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::EubDevices(devices)) => {
                            self.eub_devices = devices;
                            self.selected_eub_device = (!self.eub_devices.is_empty()).then_some(0);
                            self.status = if self.eub_devices.is_empty() {
                                self.language
                                    .text(
                                        "Không tìm thấy thiết bị Exynos EUB (04E8:1234).",
                                        "No Exynos EUB device (04E8:1234) found.",
                                    )
                                    .to_owned()
                            } else {
                                completed_status
                            };
                            self.status_is_error = false;
                        }
                        Ok(TaskOutput::EubResult(output)) => {
                            self.eub_output = output;
                            self.status = completed_status;
                            self.status_is_error = false;
                        }
                        Err(error) => {
                            self.status =
                                format!("{}: {error}", self.language.text("Lỗi", "Error"));
                            self.status_is_error = true;
                        }
                    }
                }

                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.busy = false;
                    self.status = self
                        .language
                        .text(
                            "Tác vụ nền đã dừng bất thường.",
                            "Background task stopped unexpectedly.",
                        )
                        .to_owned();
                    self.status_is_error = true;
                    break;
                }
            }
        }
    }

    fn require_device(&self) -> Result<String, String> {
        self.selected_serial.clone().ok_or_else(|| {
            "Hãy chọn một thiết bị ADB có trạng thái “device” ở tab Thiết bị.".to_owned()
        })
    }

    fn require_recovery_sideload_device(&self) -> Result<String, String> {
        let serial = self.selected_serial.clone().ok_or_else(|| {
            "Hãy vào Recovery > Apply update > Apply from ADB, rồi chọn thiết bị ở tab Thiết bị."
                .to_owned()
        })?;
        let supported = self.devices.iter().any(|device| {
            device.serial == serial
                && matches!(device.state.as_str(), "recovery" | "sideload" | "device")
        });
        if supported {
            Ok(serial)
        } else {
            Err(
                "Thiết bị chưa ở trạng thái recovery/sideload. Hãy vào menu Recovery và chọn Apply from ADB."
                    .to_owned(),
            )
        }
    }

    fn refresh_devices(&mut self) {
        self.start_task("quét thiết bị ADB", || {
            let output = run_tool("adb", &["devices".into(), "-l".into()], None, true)?;
            let mut devices = Vec::new();
            for (serial, state) in parse_devices(&String::from_utf8_lossy(&output.stdout)) {
                let mut device = Device {
                    serial: serial.clone(),
                    state: state.clone(),
                    model: String::new(),
                    android: String::new(),
                };
                if state == "device" {
                    device.model = output_text(&run_tool(
                        "adb",
                        &["shell".into(), "getprop".into(), "ro.product.model".into()],
                        Some(&serial),
                        true,
                    )?);
                    device.android = output_text(&run_tool(
                        "adb",
                        &[
                            "shell".into(),
                            "getprop".into(),
                            "ro.build.version.release".into(),
                        ],
                        Some(&serial),
                        true,
                    )?);
                }
                devices.push(device);
            }
            Ok(TaskOutput::Devices(devices))
        });
    }

    fn refresh_system_monitor(&mut self) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        self.monitor_requested_serial = Some(serial.clone());
        self.monitor_last_requested = Some(Instant::now());
        self.start_task(
            "đọc tài nguyên và thông tin thiết bị",
            move || {
                let script = concat!(
                    "echo manufacturer=$(getprop ro.product.manufacturer); ",
                    "echo model=$(getprop ro.product.model); ",
                    "echo device=$(getprop ro.product.device); ",
                    "echo soc=$(getprop ro.soc.model); ",
                    "echo board=$(getprop ro.product.board); ",
                    "echo android=$(getprop ro.build.version.release); ",
                    "echo security_patch=$(getprop ro.build.version.security_patch); ",
                    "echo abi=$(getprop ro.product.cpu.abi); ",
                    "echo kernel=$(uname -r); ",
                    "echo cpu_cores=$(getconf _NPROCESSORS_ONLN 2>/dev/null); ",
                    "echo cpu_start=$(grep '^cpu ' /proc/stat); ",
                    "sleep 1; ",
                    "echo cpu_end=$(grep '^cpu ' /proc/stat); ",
                    "cat /proc/meminfo; ",
                    "df -k /data; ",
                    "dumpsys battery"
                );
                let output = run_tool(
                    "adb",
                    &["shell".into(), "sh".into(), "-c".into(), script.into()],
                    Some(&serial),
                    true,
                )?;
                let output = String::from_utf8_lossy(&output.stdout);
                let mut monitor = parse_system_monitor(&output)?;
                monitor.serial = serial;
                Ok(TaskOutput::SystemMonitor(monitor))
            },
        );
    }

    fn install_platform_tools(&mut self) {
        self.start_task("tải và cài Android Platform Tools từ Google", || {
            let path = install_platform_tools()?;
            Ok(TaskOutput::PlatformTools(path.display().to_string()))
        });
    }

    fn install_scrcpy(&mut self) {
        self.start_task("tải và cài scrcpy đầy đủ", || {
            let path = install_scrcpy()?;
            Ok(TaskOutput::Scrcpy(path.display().to_string()))
        });
    }

    fn launch_scrcpy(&mut self) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        let executable = match resolve_scrcpy() {
            Ok(path) => path,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        let mut args = vec![
            format!("--serial={serial}"),
            "--video-codec=h264".to_owned(),
        ];
        if let Ok(max_size) = self.scrcpy_max_size.trim().parse::<u32>() {
            args.push(format!("--max-size={max_size}"));
        }
        if let Ok(bitrate) = self.scrcpy_bitrate.trim().parse::<u32>() {
            args.push(format!("--video-bit-rate={bitrate}M"));
        }
        if let Ok(max_fps) = self.scrcpy_max_fps.trim().parse::<u32>() {
            args.push(format!("--max-fps={max_fps}"));
        }
        if self.scrcpy_fullscreen {
            args.push("--fullscreen".to_owned());
        }
        if self.scrcpy_always_on_top {
            args.push("--always-on-top".to_owned());
        }
        if self.scrcpy_turn_screen_off {
            args.push("--turn-screen-off".to_owned());
        }

        let mut command = Command::new(&executable);
        command.current_dir(executable.parent().unwrap_or(&executable));
        command.args(args);
        match command.spawn() {
            Ok(_) => {
                self.status = self.language.text(
                    "Đã mở scrcpy đầy đủ trong cửa sổ riêng.",
                    "Opened full scrcpy in a dedicated window.",
                ).to_owned();
                self.status_is_error = false;
            }
            Err(error) => self.set_error(format!(
                "{}: {error}",
                self.language.text("Không thể mở scrcpy", "Could not launch scrcpy")
            )),
        }
    }

    fn refresh_packages(&mut self) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        let show_system = self.show_system_packages;
        self.start_task("tải danh sách ứng dụng", move || {
            let mut args = vec![
                "shell".to_owned(),
                "pm".to_owned(),
                "list".to_owned(),
                "packages".to_owned(),
            ];
            if !show_system {
                args.push("-3".to_owned());
            }
            let output = run_tool("adb", &args, Some(&serial), true)?;
            let packages = parse_packages(&String::from_utf8_lossy(&output.stdout));
            Ok(TaskOutput::Packages(packages))
        });
    }

    fn disable_package(&mut self) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        let Some(package) = self.selected_package.clone() else {
            self.set_error("Hãy chọn một package.".to_owned());
            return;
        };
        self.pending_action = Some(PendingAction::DisablePackage { serial, package });
    }

    fn uninstall_package(&mut self) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        let Some(package) = self.selected_package.clone() else {
            self.set_error("Hãy chọn một package.".to_owned());
            return;
        };
        self.pending_action = Some(PendingAction::UninstallPackage { serial, package });
    }

    fn restore_package(&mut self) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        let Some(package) = self.selected_package.clone() else {
            self.set_error("Hãy chọn một package.".to_owned());
            return;
        };
        self.start_task(&format!("khôi phục {package}"), move || {
            run_tool(
                "adb",
                &[
                    "shell".into(),
                    "pm".into(),
                    "install-existing".into(),
                    "--user".into(),
                    "0".into(),
                    package.clone(),
                ],
                Some(&serial),
                true,
            )?;
            let output = run_tool(
                "adb",
                &[
                    "shell".into(),
                    "pm".into(),
                    "enable".into(),
                    "--user".into(),
                    "0".into(),
                    package.clone(),
                ],
                Some(&serial),
                true,
            )?;
            Ok(TaskOutput::Action(success_message(
                output,
                "Đã gửi lệnh khôi phục.",
            )))
        });
    }

    fn request_adb_sideload(&mut self) {
        let serial = match self.require_recovery_sideload_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        let Some(path) = FileDialog::new()
            .add_filter("Android update package", &["zip"])
            .pick_file()
        else {
            return;
        };
        self.pending_action = Some(PendingAction::AdbSideload { serial, path });
    }

    fn install_apk(&mut self) {
        let Some(path) = FileDialog::new()
            .add_filter("Android package", &["apk"])
            .pick_file()
        else {
            return;
        };
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        self.start_task("cài APK", move || {
            let output = run_tool(
                "adb",
                &[
                    "install".into(),
                    "-r".into(),
                    path.to_string_lossy().into_owned(),
                ],
                Some(&serial),
                true,
            )?;
            Ok(TaskOutput::Action(output_text(&output)))
        });
    }

    fn push_file(&mut self) {
        let Some(path) = self.local_file.clone() else {
            self.set_error("Hãy chọn tệp trên máy tính trước.".to_owned());
            return;
        };
        let remote = self.remote_path.trim().to_owned();
        if remote.is_empty() {
            self.set_error("Hãy nhập đường dẫn đích trên điện thoại.".to_owned());
            return;
        }
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        self.start_task("gửi tệp", move || {
            let output = run_tool(
                "adb",
                &["push".into(), path.to_string_lossy().into_owned(), remote],
                Some(&serial),
                true,
            )?;
            Ok(TaskOutput::Action(success_message(output, "Đã gửi tệp.")))
        });
    }

    fn pull_file(&mut self) {
        let remote = self.remote_path.trim().to_owned();
        if remote.is_empty() {
            self.set_error("Hãy nhập đường dẫn nguồn trên điện thoại.".to_owned());
            return;
        }
        let Some(path) = FileDialog::new().set_file_name("download").save_file() else {
            return;
        };
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        self.start_task("tải tệp", move || {
            let output = run_tool(
                "adb",
                &["pull".into(), remote, path.to_string_lossy().into_owned()],
                Some(&serial),
                true,
            )?;
            Ok(TaskOutput::Action(success_message(output, "Đã tải tệp.")))
        });
    }

    fn save_logcat(&mut self) {
        let Some(path) = FileDialog::new()
            .add_filter("Text file", &["txt"])
            .set_file_name("logcat.txt")
            .save_file()
        else {
            return;
        };
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        self.start_task("lưu logcat", move || {
            let output = run_tool(
                "adb",
                &["logcat".into(), "-d".into(), "-t".into(), "500".into()],
                Some(&serial),
                true,
            )?;
            fs::write(&path, output.stdout)
                .map_err(|error| format!("Không thể lưu logcat tại {}: {error}", path.display()))?;
            Ok(TaskOutput::Action(format!(
                "Đã lưu logcat tại: {}",
                path.display()
            )))
        });
    }

    fn capture_screenshot(&mut self) {
        let Some(path) = FileDialog::new()
            .add_filter("PNG image", &["png"])
            .set_file_name("screenshot.png")
            .save_file()
        else {
            return;
        };
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        self.start_task("chụp màn hình", move || {
            let output = run_tool(
                "adb",
                &["exec-out".into(), "screencap".into(), "-p".into()],
                Some(&serial),
                true,
            )?;
            fs::write(&path, output.stdout)
                .map_err(|error| format!("Không thể lưu ảnh tại {}: {error}", path.display()))?;
            Ok(TaskOutput::Action(format!(
                "Đã lưu ảnh tại: {}",
                path.display()
            )))
        });
    }

    fn refresh_screen_mirror_frame(&mut self) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        self.start_task("chụp khung hình màn hình", move || {
            let output = run_tool(
                "adb",
                &["exec-out".into(), "screencap".into(), "-p".into()],
                Some(&serial),
                true,
            )?;
            Ok(TaskOutput::ScreenFrame(output.stdout))
        });
    }

    fn send_screen_tap(&mut self, x: u32, y: u32) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        self.start_task("gửi thao tác chạm màn hình", move || {
            let output = run_tool(
                "adb",
                &[
                    "shell".into(),
                    "input".into(),
                    "tap".into(),
                    x.to_string(),
                    y.to_string(),
                ],
                Some(&serial),
                true,
            )?;
            Ok(TaskOutput::Action(success_message(
                output,
                "Đã gửi thao tác chạm.",
            )))
        });
    }

    fn send_screen_text(&mut self) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        let text = self.screen_mirror_key_text.trim().replace(' ', "%s");
        if text.is_empty() {
            return;
        }
        self.screen_mirror_key_text.clear();
        self.start_task("gửi văn bản bàn phím", move || {
            let output = run_tool(
                "adb",
                &["shell".into(), "input".into(), "text".into(), text],
                Some(&serial),
                true,
            )?;
            Ok(TaskOutput::Action(success_message(
                output,
                "Đã gửi văn bản.",
            )))
        });
    }

    fn send_android_key(&mut self, label: &str, keycode: i32) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        let label = label.to_owned();
        self.start_task(&format!("gửi phím Android {label}"), move || {
            let output = run_tool(
                "adb",
                &android_keyevent_args(keycode),
                Some(&serial),
                true,
            )?;
            Ok(TaskOutput::Action(success_message(
                output,
                &format!("Đã gửi phím {label}."),
            )))
        });
    }

    fn request_animations(&mut self, value: &'static str) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        self.pending_action = Some(PendingAction::SetAnimations { serial, value });
    }

    fn request_reboot(&mut self, mode: RebootMode) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        let action = PendingAction::Reboot { serial, mode };
        if mode == RebootMode::Normal {
            self.confirm_pending_action(action);
        } else {
            self.pending_action = Some(action);
        }
    }

    fn request_soft_reboot(&mut self) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        self.pending_action = Some(PendingAction::SoftReboot { serial });
    }

    fn check_fastboot(&mut self) {
        self.start_task("kiểm tra Fastboot", || {
            let output = run_tool("fastboot", &["devices".into(), "-l".into()], None, true)?;
            let output = output_text(&output);
            let output = if output.is_empty() {
                "Không thấy thiết bị Fastboot.".to_owned()
            } else {
                output
            };
            Ok(TaskOutput::Fastboot(output))
        });
    }

    fn read_fastboot_info(&mut self) {
        self.start_task("đọc thông tin Fastboot", || {
            let devices_output = run_tool("fastboot", &["devices".into(), "-l".into()], None, true)?;
            let devices_text = output_text(&devices_output);
            let serial = devices_text
                .lines()
                .filter_map(|line| line.split_whitespace().next())
                .find(|serial| !serial.is_empty())
                .map(str::to_owned);

            let mut report = if devices_text.trim().is_empty() {
                "Không thấy thiết bị Fastboot.\n".to_owned()
            } else {
                format!("Thiết bị Fastboot:\n{devices_text}\n\nThông tin đọc từ bootloader:\n")
            };

            let Some(serial) = serial else {
                return Ok(TaskOutput::Fastboot(report));
            };

            for variable in [
                "product",
                "model",
                "bootloader",
                "baseband",
                "serialno",
                "secure",
                "unlocked",
                "is-userspace",
                "current-slot",
                "slot-count",
                "battery-voltage",
                "battery-soc-ok",
                "variant",
                "hw-revision",
            ] {
                let args = ["-s".to_owned(), serial.clone(), "getvar".to_owned(), variable.to_owned()];
                let output = run_tool("fastboot", &args, None, false);
                match output {
                    Ok(output) => {
                        let text = output_text(&output);
                        if !text.is_empty() {
                            report.push_str(&format!("{variable}: {text}\n"));
                        }
                    }
                    Err(_) => {}
                }
            }

            let partitions = run_tool(
                "fastboot",
                &["-s".to_owned(), serial, "getvar".to_owned(), "all".to_owned()],
                None,
                false,
            );
            if let Ok(output) = partitions {
                let text = output_text(&output);
                if !text.is_empty() {
                    report.push_str("\ngetvar all:\n");
                    report.push_str(&text);
                }
            }
            Ok(TaskOutput::Fastboot(report))
        });
    }

    fn request_fastboot_reboot(&mut self, target: &str) {
        let Ok(serial) = fastboot_serial() else {
            self.set_error("Không tìm thấy thiết bị Fastboot.".to_owned());
            return;
        };
        self.pending_action = Some(PendingAction::FastbootReboot {
            serial,
            target: target.to_owned(),
        });
    }

    fn request_fastboot_set_slot(&mut self) {
        let Ok(serial) = fastboot_serial() else {
            self.set_error("Không tìm thấy thiết bị Fastboot.".to_owned());
            return;
        };
        let slot = self.fastboot_slot.trim().to_lowercase();
        if slot != "a" && slot != "b" {
            self.set_error("Slot Fastboot chỉ hợp lệ là a hoặc b.".to_owned());
            return;
        }
        self.pending_action = Some(PendingAction::FastbootSetSlot { serial, slot });
    }

    fn request_fastboot_erase(&mut self) {
        let Ok(serial) = fastboot_serial() else {
            self.set_error("Không tìm thấy thiết bị Fastboot.".to_owned());
            return;
        };
        let partition = self.fastboot_partition.trim().to_owned();
        if partition.is_empty() {
            self.set_error("Hãy nhập tên partition cần erase.".to_owned());
            return;
        }
        self.pending_action = Some(PendingAction::FastbootErase {
            serial,
            partition,
        });
    }

    fn request_fastboot_flash(&mut self) {
        let Ok(serial) = fastboot_serial() else {
            self.set_error("Không tìm thấy thiết bị Fastboot.".to_owned());
            return;
        };
        let partition = self.fastboot_partition.trim().to_owned();
        if partition.is_empty() {
            self.set_error("Hãy nhập tên partition cần flash.".to_owned());
            return;
        }
        let Some(path) = self.fastboot_flash_file.clone().or_else(|| {
            FileDialog::new()
                .add_filter("Boot image", &["img", "bin"])
                .pick_file()
        }) else {
            return;
        };
        self.pending_action = Some(PendingAction::FastbootFlash {
            serial,
            partition,
            path,
        });
    }

    fn check_root(&mut self) {
        let serial = match self.require_device() {
            Ok(serial) => serial,
            Err(error) => {
                self.set_error(error);
                return;
            }
        };
        self.start_task("kiểm tra root", move || {
            let output = run_tool(
                "adb",
                &["shell".into(), "su".into(), "-c".into(), "id".into()],
                Some(&serial),
                false,
            )?;
            let text = output_text(&output);
            let report = if text.contains("uid=0") {
                format!("Thiết bị cấp quyền root:\n{text}")
            } else {
                let details = if text.is_empty() {
                    "Không có thông tin phản hồi.".to_owned()
                } else {
                    text
                };
                format!(
                    "Không xác nhận được quyền root (thiết bị có thể chưa root, hoặc yêu cầu su bị từ chối).\n{details}"
                )
            };
            Ok(TaskOutput::Root(report))
        });
    }

    fn open_mtp(&mut self) {
        #[cfg(windows)]
        let result = Command::new("explorer.exe")
            .arg("shell:MyComputerFolder")
            .spawn();
        #[cfg(not(windows))]
        let result: Result<std::process::Child, std::io::Error> = Err(std::io::Error::other(
            "MTP Explorer chỉ hỗ trợ trên Windows.",
        ));
        match result {
            Ok(_) => {
                self.status = "Đã mở This PC; chọn điện thoại để duyệt MTP.".to_owned();
                self.status_is_error = false;
            }
            Err(error) => self.set_error(format!("Không thể mở This PC: {error}")),
        }
    }

    fn refresh_mtp_devices(&mut self) {
        self.start_task("quét thiết bị MTP", || {
            let devices = MtpDevice::list_devices()
                .map_err(|error| format!("Không thể quét thiết bị MTP: {error}"))?
                .into_iter()
                .map(|device| {
                    let manufacturer = device.manufacturer.as_deref().unwrap_or("Thiết bị");
                    let product = device.product.as_deref().unwrap_or("MTP");
                    MtpDeviceOption {
                        location_id: device.location_id,
                        vendor_id: device.vendor_id,
                        product_id: device.product_id,
                        label: format!("{manufacturer} {product}"),
                    }
                })
                .collect();
            Ok(TaskOutput::MtpDevices(devices))
        });
    }

    fn connect_mtp(&mut self) {
        let Some(location_id) = self
            .selected_mtp_device
            .and_then(|index| self.mtp_devices.get(index))
            .map(|device| device.location_id)
        else {
            self.set_error("Hãy quét và chọn một thiết bị MTP.".to_owned());
            return;
        };
        self.start_task("kết nối MTP và đọc bộ nhớ", move || {
            let (device_info, storages, entries) = with_mtp_runtime(async move {
                let device = MtpDevice::open_by_location(location_id)
                    .await
                    .map_err(|error| format!("Không thể mở thiết bị MTP: {error}"))?;
                let info = device.device_info();
                let device_info = MtpDeviceDetails {
                    manufacturer: info.manufacturer.clone(),
                    model: info.model.clone(),
                    device_version: info.device_version.clone(),
                    serial_number: info.serial_number.clone(),
                };
                let storages = device
                    .storages()
                    .await
                    .map_err(|error| format!("Không thể đọc bộ nhớ MTP: {error}"))?;
                let options: Vec<_> = storages
                    .iter()
                    .enumerate()
                    .map(|(index, storage)| MtpStorageOption {
                        index,
                        label: storage.info().description.clone(),
                        total_capacity: storage.info().total_capacity,
                        free_space: storage.info().free_space,
                        is_writable: storage.info().is_writable,
                    })
                    .collect();
                let entries = if let Some(storage) = storages.first() {
                    list_mtp_entries(storage, None)
                        .await
                        .map_err(|error| format!("Không thể đọc thư mục gốc MTP: {error}"))?
                } else {
                    Vec::new()
                };
                Ok((device_info, options, entries))
            })?;
            Ok(TaskOutput::MtpConnected {
                device_info,
                storages,
                entries,
            })
        });
    }

    fn refresh_download_ports(&mut self) {
        self.start_task("quét cổng Download Mode Samsung", || {
            Ok(TaskOutput::DownloadPorts(
                download_mode::list_samsung_ports()?,
            ))
        });
    }

    fn read_download_mode(&mut self) {
        let Some(port_name) = self
            .selected_download_port
            .and_then(|index| self.download_ports.get(index))
            .map(|port| port.name.clone())
        else {
            self.set_error("Hãy quét và chọn cổng COM Samsung.".to_owned());
            return;
        };
        self.start_task(
            "đọc Download Mode (mã thiết bị và PIT)",
            move || {
                let report = download_mode::read_device(&port_name)?;
                Ok(TaskOutput::DownloadReport(report))
            },
        );
    }

    fn request_exit_download_mode(&mut self) {
        let Some(port_name) = self
            .selected_download_port
            .and_then(|index| self.download_ports.get(index))
            .map(|port| port.name.clone())
        else {
            self.set_error(
                self.language
                    .text(
                        "Hãy quét và chọn cổng COM Samsung.",
                        "Scan for and select a Samsung COM port.",
                    )
                    .to_owned(),
            );
            return;
        };
        self.pending_action = Some(PendingAction::ExitDownloadMode { port_name });
    }

    fn request_force_eub_mode(&mut self) {
        let Some(port_name) = self
            .selected_download_port
            .and_then(|index| self.download_ports.get(index))
            .map(|port| port.name.clone())
        else {
            self.set_error(
                self.language
                    .text(
                        "Hãy quét và chọn cổng COM Samsung.",
                        "Scan for and select a Samsung COM port.",
                    )
                    .to_owned(),
            );
            return;
        };
        self.pending_action = Some(PendingAction::ForceEubMode { port_name });
    }

    fn refresh_eub_devices(&mut self) {
        self.start_task("quét thiết bị Exynos EUB", || {
            Ok(TaskOutput::EubDevices(eub_mode::list_eub_devices()?))
        });
    }

    fn add_eub_stage(&mut self) {
        let Some(path) = FileDialog::new()
            .add_filter("Binary", &["bin", "img"])
            .pick_file()
        else {
            return;
        };

        let addr_str = self
            .eub_load_addr
            .trim()
            .trim_start_matches("0x")
            .trim_start_matches("0X");
        let Ok(load_addr) = u32::from_str_radix(addr_str, 16) else {
            self.set_error(
                self.language
                    .text(
                        "Địa chỉ tải hex không hợp lệ (ví dụ: 0x02021800).",
                        "Invalid hex load address (e.g. 0x02021800).",
                    )
                    .to_owned(),
            );
            return;
        };

        let name = if self.eub_stage_name.trim().is_empty() {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("stage.bin")
                .to_owned()
        } else {
            self.eub_stage_name.trim().to_owned()
        };

        self.eub_stages.push(EubStage {
            name,
            load_addr,
            file_path: path,
        });
    }

    fn run_eub_recovery(&mut self) {
        if self.eub_stages.is_empty() {
            self.set_error(
                self.language
                    .text(
                        "Hãy thêm ít nhất một tệp giai đoạn trước khi nạp.",
                        "Add at least one stage file before flashing.",
                    )
                    .to_owned(),
            );
            return;
        }
        let stages = self.eub_stages.clone();
        self.start_task("nạp chuỗi khởi động Exynos EUB", move || {
            let report =
                with_mtp_runtime(async move { eub_mode::send_eub_stages(stages).await })?;
            Ok(TaskOutput::EubResult(report))
        });
    }

    fn refresh_mtp_folder(&mut self, location_id: u64, storage_index: usize, path: Vec<String>) {
        self.start_task("đọc thư mục MTP", move || {
            let target_path = path.clone();
            let entries = with_mtp_runtime(async move {
                let device = MtpDevice::open_by_location(location_id)
                    .await
                    .map_err(|error| format!("Không thể mở thiết bị MTP: {error}"))?;
                let storages = device
                    .storages()
                    .await
                    .map_err(|error| format!("Không thể đọc bộ nhớ MTP: {error}"))?;
                let storage = storages.get(storage_index).ok_or_else(|| {
                    "Bộ nhớ MTP không còn khả dụng; hãy kết nối lại thiết bị.".to_owned()
                })?;
                let parent = resolve_mtp_parent(storage, &target_path)
                    .await
                    .map_err(|error| format!("Không thể mở thư mục MTP: {error}"))?;
                list_mtp_entries(storage, parent)
                    .await
                    .map_err(|error| format!("Không thể liệt kê thư mục MTP: {error}"))
            })?;
            Ok(TaskOutput::MtpEntries { path, entries })
        });
    }

    fn open_selected_mtp_folder(&mut self) {
        let Some(entry) = self
            .selected_mtp_entry
            .as_ref()
            .and_then(|name| self.mtp_entries.iter().find(|entry| &entry.name == name))
        else {
            self.set_error("Hãy chọn một thư mục.".to_owned());
            return;
        };
        if !entry.is_folder {
            self.set_error("Mục đã chọn không phải là thư mục.".to_owned());
            return;
        }
        let Some(location_id) = self
            .selected_mtp_device
            .and_then(|index| self.mtp_devices.get(index))
            .map(|device| device.location_id)
        else {
            self.set_error("Hãy kết nối thiết bị MTP trước.".to_owned());
            return;
        };
        let Some(storage_index) = self.selected_mtp_storage else {
            self.set_error("Hãy chọn bộ nhớ MTP.".to_owned());
            return;
        };
        let mut path = self.mtp_path.clone();
        path.push(entry.name.clone());
        self.refresh_mtp_folder(location_id, storage_index, path);
    }

    fn go_up_mtp_folder(&mut self) {
        if self.mtp_path.is_empty() {
            return;
        }
        let Some(location_id) = self
            .selected_mtp_device
            .and_then(|index| self.mtp_devices.get(index))
            .map(|device| device.location_id)
        else {
            self.set_error("Hãy kết nối thiết bị MTP trước.".to_owned());
            return;
        };
        let Some(storage_index) = self.selected_mtp_storage else {
            self.set_error("Hãy chọn bộ nhớ MTP.".to_owned());
            return;
        };
        let mut path = self.mtp_path.clone();
        path.pop();
        self.refresh_mtp_folder(location_id, storage_index, path);
    }

    fn transfer_mtp_file(&mut self, upload: bool) {
        let Some(location_id) = self
            .selected_mtp_device
            .and_then(|index| self.mtp_devices.get(index))
            .map(|device| device.location_id)
        else {
            self.set_error("Hãy kết nối thiết bị MTP trước.".to_owned());
            return;
        };
        let Some(storage_index) = self.selected_mtp_storage else {
            self.set_error("Hãy chọn bộ nhớ MTP.".to_owned());
            return;
        };
        let path = self.mtp_path.clone();
        if upload {
            let Some(local_path) = FileDialog::new().pick_file() else {
                return;
            };
            self.start_task("gửi tệp qua MTP", move || {
                let filename = local_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| "Tên tệp không hợp lệ hoặc không hỗ trợ Unicode.".to_owned())?
                    .to_owned();
                let file = fs::File::open(&local_path).map_err(|error| {
                    format!("Không thể mở tệp {}: {error}", local_path.display())
                })?;
                let size = file
                    .metadata()
                    .map_err(|error| format!("Không thể đọc kích thước tệp: {error}"))?
                    .len();
                with_mtp_runtime(async move {
                    let device = MtpDevice::open_by_location(location_id)
                        .await
                        .map_err(|error| format!("Không thể mở thiết bị MTP: {error}"))?;
                    let storages = device
                        .storages()
                        .await
                        .map_err(|error| format!("Không thể đọc bộ nhớ MTP: {error}"))?;
                    let storage = storages.get(storage_index).ok_or_else(|| {
                        "Bộ nhớ MTP không còn khả dụng; hãy kết nối lại thiết bị.".to_owned()
                    })?;
                    if !storage.info().is_writable {
                        return Err("Bộ nhớ MTP hiện chỉ cho phép đọc.".to_owned());
                    }
                    let parent = resolve_mtp_parent(storage, &path)
                        .await
                        .map_err(|error| format!("Không thể mở thư mục MTP: {error}"))?;
                    let data = stream::try_unfold(file, |mut file| async move {
                        let mut buffer = vec![0_u8; 64 * 1024];
                        match file.read(&mut buffer) {
                            Ok(0) => Ok(None),
                            Ok(read) => {
                                buffer.truncate(read);
                                Ok(Some((bytes::Bytes::from(buffer), file)))
                            }
                            Err(error) => Err(error),
                        }
                    })
                    .boxed();
                    storage
                        .upload(parent, NewObjectInfo::file(filename, size), data)
                        .await
                        .map_err(|error| format!("Không tải tệp lên được: {error}"))?;
                    Ok("Đã gửi tệp qua MTP.".to_owned())
                })
                .map(TaskOutput::MtpAction)
            });
        } else {
            let Some(name) = self.selected_mtp_entry.clone() else {
                self.set_error("Hãy chọn một tệp để tải xuống.".to_owned());
                return;
            };
            let Some(entry) = self.mtp_entries.iter().find(|entry| entry.name == name) else {
                self.set_error("Tệp đã chọn không còn trong thư mục hiện tại.".to_owned());
                return;
            };
            if entry.is_folder {
                self.set_error("Hãy chọn tệp, không phải thư mục.".to_owned());
                return;
            }
            let Some(local_path) = FileDialog::new().set_file_name(&name).save_file() else {
                return;
            };
            self.start_task("tải tệp MTP về máy tính", move || {
                with_mtp_runtime(async move {
                    let device = MtpDevice::open_by_location(location_id)
                        .await
                        .map_err(|error| format!("Không thể mở thiết bị MTP: {error}"))?;
                    let storages = device
                        .storages()
                        .await
                        .map_err(|error| format!("Không thể đọc bộ nhớ MTP: {error}"))?;
                    let storage = storages.get(storage_index).ok_or_else(|| {
                        "Bộ nhớ MTP không còn khả dụng; hãy kết nối lại thiết bị.".to_owned()
                    })?;
                    let parent = resolve_mtp_parent(storage, &path)
                        .await
                        .map_err(|error| format!("Không thể mở thư mục MTP: {error}"))?;
                    let entries = storage
                        .list_objects(parent)
                        .await
                        .map_err(|error| format!("Không thể liệt kê thư mục MTP: {error}"))?;
                    let file = entries
                        .into_iter()
                        .find(|entry| entry.filename == name && entry.is_file())
                        .ok_or_else(|| "Không tìm thấy tệp đã chọn trên thiết bị.".to_owned())?;
                    let mut download = storage
                        .download(file.handle, ByteRange::Full)
                        .await
                        .map_err(|error| format!("Không thể bắt đầu tải tệp: {error}"))?;
                    let mut destination = fs::File::create(&local_path).map_err(|error| {
                        format!("Không thể tạo tệp {}: {error}", local_path.display())
                    })?;
                    while let Some(chunk) = download.next_chunk().await {
                        let chunk =
                            chunk.map_err(|error| format!("Lỗi khi nhận dữ liệu MTP: {error}"))?;
                        destination.write_all(&chunk).map_err(|error| {
                            format!("Không thể ghi tệp {}: {error}", local_path.display())
                        })?;
                    }
                    destination.flush().map_err(|error| {
                        format!("Không thể hoàn tất tệp {}: {error}", local_path.display())
                    })?;
                    Ok(format!("Đã tải tệp về: {}", local_path.display()))
                })
                .map(TaskOutput::MtpAction)
            });
        }
    }

    fn confirm_pending_action(&mut self, action: PendingAction) {
        let language = self.language;
        match action {
            PendingAction::DisablePackage { serial, package } => {
                self.start_task(&format!("vô hiệu hóa {package}"), move || {
                    let output = run_tool(
                        "adb",
                        &[
                            "shell".into(),
                            "pm".into(),
                            "disable-user".into(),
                            "--user".into(),
                            "0".into(),
                            package.clone(),
                        ],
                        Some(&serial),
                        true,
                    )?;
                    Ok(TaskOutput::Action(success_message(
                        output,
                        "Đã gửi lệnh vô hiệu hóa.",
                    )))
                });
            }
            PendingAction::UninstallPackage { serial, package } => {
                self.start_task(
                    &format!("gỡ cài đặt {package} cho user 0"),
                    move || {
                        let output = run_tool(
                            "adb",
                            &uninstall_user_zero_args(&package),
                            Some(&serial),
                            true,
                        )?;
                        Ok(TaskOutput::PackageUninstalled {
                            package,
                            output: success_message(output, "Đã gỡ package cho user 0."),
                        })
                    },
                );
            }
            PendingAction::SetAnimations { serial, value } => {
                self.start_task("cập nhật animation", move || {
                    for setting in [
                        "window_animation_scale",
                        "transition_animation_scale",
                        "animator_duration_scale",
                    ] {
                        run_tool(
                            "adb",
                            &[
                                "shell".into(),
                                "settings".into(),
                                "put".into(),
                                "global".into(),
                                setting.into(),
                                value.into(),
                            ],
                            Some(&serial),
                            true,
                        )?;
                    }
                    Ok(TaskOutput::Action(format!(
                        "Đã đặt các hiệu ứng chuyển động thành {value}x."
                    )))
                });
            }
            PendingAction::Reboot { serial, mode } => {
                self.start_task(
                    &format!(
                        "{} {}",
                        language.text("reboot vào", "Reboot to"),
                        mode.label(language)
                    ),
                    move || {
                        let mut args = vec!["reboot".to_owned()];
                        if let Some(argument) = mode.adb_argument() {
                            args.push(argument.to_owned());
                        }
                        let output = run_tool("adb", &args, Some(&serial), true)?;
                        Ok(TaskOutput::Action(success_message(
                            output,
                            &format!(
                                "{} {}.",
                                language.text("Đã gửi lệnh reboot vào", "Reboot command sent to"),
                                mode.label(language)
                            ),
                        )))
                    },
                );
            }
            PendingAction::SoftReboot { serial } => {
                self.start_task("khởi động mềm Android", move || {
                    let output = run_tool(
                        "adb",
                        &[
                            "shell".into(),
                            "setprop".into(),
                            "ctl.restart".into(),
                            "zygote".into(),
                        ],
                        Some(&serial),
                        true,
                    )?;
                    Ok(TaskOutput::Action(success_message(
                        output,
                        language.text(
                            "Đã gửi yêu cầu khởi động lại Android framework.",
                            "Android framework restart requested.",
                        ),
                    )))
                });
            }
            PendingAction::FastbootReboot { serial, target } => {
                self.start_task(
                    &format!("reboot Fastboot vào {target}"),
                    move || {
                        let args = if target == "system" {
                            fastboot_reboot_args(&serial)
                        } else {
                            fastboot_reboot_target_args(&serial, &target)
                        };
                        let output = run_tool("fastboot", &args, None, true)?;
                        Ok(TaskOutput::Fastboot(success_message(
                            output,
                            "Đã gửi lệnh reboot Fastboot.",
                        )))
                    },
                );
            }
            PendingAction::FastbootSetSlot { serial, slot } => {
                self.start_task(
                    &format!("đặt slot khởi động Fastboot thành {slot}"),
                    move || {
                        let output = run_tool(
                            "fastboot",
                            &fastboot_set_active_slot_args(&serial, &slot),
                            None,
                            true,
                        )?;
                        Ok(TaskOutput::Fastboot(success_message(
                            output,
                            &format!("Đã đặt slot active thành {slot}."),
                        )))
                    },
                );
            }
            PendingAction::FastbootErase { serial, partition } => {
                self.start_task(
                    &format!("xóa partition Fastboot {partition}"),
                    move || {
                        let output = run_tool(
                            "fastboot",
                            &fastboot_erase_args(&serial, &partition),
                            None,
                            true,
                        )?;
                        Ok(TaskOutput::Fastboot(success_message(
                            output,
                            &format!("Đã gửi lệnh erase cho {partition}."),
                        )))
                    },
                );
            }
            PendingAction::FastbootFlash { serial, partition, path } => {
                self.start_task(
                    &format!("flash partition Fastboot {partition}"),
                    move || {
                        let output = run_tool(
                            "fastboot",
                            &fastboot_flash_args(&serial, &partition, &path),
                            None,
                            true,
                        )?;
                        Ok(TaskOutput::Fastboot(success_message(
                            output,
                            &format!("Đã gửi lệnh flash cho {partition}."),
                        )))
                    },
                );
            }
            PendingAction::AdbSideload { serial, path } => {
                self.start_task(
                    &format!("ADB sideload {}", path.display()),
                    move || {
                        let output = run_tool(
                            "adb",
                            &adb_sideload_args(&path),
                            Some(&serial),
                            true,
                        )?;
                        Ok(TaskOutput::Action(success_message(
                            output,
                            "ADB sideload đã hoàn tất.",
                        )))
                    },
                );
            }
            PendingAction::ExitDownloadMode { port_name } => {
                let success_message = language
                    .text(
                        "Đã gửi yêu cầu thoát Download Mode và khởi động lại máy.",
                        "Exit Download Mode and reboot request sent.",
                    )
                    .to_owned();
                self.start_task(
                    language.text("thoát Download Mode", "exit Download Mode"),
                    move || {
                        download_mode::exit_download_mode(&port_name)?;
                        Ok(TaskOutput::Action(success_message))
                    },
                );
            }
            PendingAction::ForceEubMode { port_name } => {
                let success_message = language
                    .text(
                        "Đã gửi lệnh buộc chuyển sang Exynos EUB Mode.",
                        "Force Exynos EUB Mode command sent.",
                    )
                    .to_owned();
                self.start_task(
                    language.text("buộc vào EUB Mode", "force EUB Mode"),
                    move || {
                        download_mode::force_eub_mode(&port_name)?;
                        Ok(TaskOutput::Action(success_message))
                    },
                );
            }
        }
    }

    fn set_error(&mut self, error: String) {
        self.status = format!("{}: {error}", self.language.text("Lỗi", "Error"));
        self.status_is_error = true;
    }

    fn show_devices(&mut self, ui: &mut egui::Ui) {
        let language = self.language;
        if ui
            .add_enabled(
                !self.busy,
                egui::Button::new(language.text("Làm mới thiết bị", "Refresh devices")),
            )
            .clicked()
        {
            self.refresh_devices();
        }
        ui.horizontal(|ui| {
            if self.adb_available {
                ui.label(language.text(
                    "ADB sẵn sàng. Kết nối điện thoại và bấm “Làm mới thiết bị”.",
                    "ADB is ready. Connect your phone and select “Refresh devices”.",
                ));
            } else {
                ui.label(language.text("Chưa có ADB trên máy.", "ADB is not installed."));
                if ui
                    .add_enabled(
                        !self.busy,
                        egui::Button::new(language.text(
                            "Tải và cài ADB + Fastboot",
                            "Download and install ADB + Fastboot",
                        )),
                    )
                    .clicked()
                {
                    self.install_platform_tools();
                }
            }
        });
        ui.label(language.text(
            "Tải trực tiếp từ máy chủ Google; chỉ cần thực hiện một lần.",
            "Downloaded directly from Google; this is a one-time setup.",
        ));
        ui.label(language.text(
            "Chọn thiết bị có trạng thái “device” để thao tác.",
            "Select a device with the “device” status to continue.",
        ));
        ui.add_space(8.0);
        egui::Grid::new("device_header")
            .num_columns(4)
            .striped(true)
            .show(ui, |ui| {
                ui.strong("Serial");
                ui.strong(language.text("Trạng thái", "Status"));
                ui.strong(language.text("Thiết bị", "Model"));
                ui.strong("Android");
                ui.end_row();
                for device in &self.devices {
                    let selected = self.selected_serial.as_deref() == Some(device.serial.as_str());
                    if ui.selectable_label(selected, &device.serial).clicked()
                        && matches!(device.state.as_str(), "device" | "recovery" | "sideload")
                    {
                        self.selected_serial = Some(device.serial.clone());
                    }
                    ui.label(&device.state);
                    ui.label(&device.model);
                    ui.label(&device.android);
                    ui.end_row();
                }
            });
        if self.devices.is_empty() {
            ui.label(language.text("Chưa phát hiện thiết bị ADB.", "No ADB devices detected."));
        }
        ui.add_space(12.0);
        ui.label(language.text(
            "Bật USB debugging trên điện thoại và chấp nhận dấu vân tay RSA khi được hỏi.",
            "Enable USB debugging and accept the RSA fingerprint prompt on your phone.",
        ));
        ui.separator();
        ui.heading(language.text("Khởi động lại thiết bị", "Reboot device"));
        ui.label(language.text(
            "Cần chọn thiết bị ADB đang ở trạng thái “device”.",
            "Select an ADB device with the “device” status first.",
        ));
        let reboot_enabled = !self.busy && self.selected_serial.is_some();
        ui.horizontal_wrapped(|ui| {
            for (mode, label) in [
                (
                    RebootMode::Normal,
                    language.text("Khởi động lại máy", "Reboot"),
                ),
                (RebootMode::Download, language.text("Download", "Download")),
                (
                    RebootMode::Bootloader,
                    language.text("Bootloader", "Bootloader"),
                ),
                (
                    RebootMode::Fastbootd,
                    language.text("FastbootD", "FastbootD"),
                ),
                (RebootMode::Recovery, language.text("Recovery", "Recovery")),
                (RebootMode::Edl, language.text("EDL", "EDL")),
            ] {
                if ui
                    .add_enabled(reboot_enabled, egui::Button::new(label))
                    .clicked()
                {
                    self.request_reboot(mode);
                }
            }
            if ui
                .add_enabled(
                    reboot_enabled,
                    egui::Button::new(language.text("Khởi động mềm", "Soft reboot")),
                )
                .clicked()
            {
                self.request_soft_reboot();
            }
        });
    }

    fn show_system_monitor(&mut self, ui: &mut egui::Ui) {
        let language = self.language;
        ui.heading(language.text("Giám sát hệ thống", "System monitor"));
        ui.label(language.text(
            "Thông tin chỉ đọc qua ADB; tự làm mới mỗi 1 giây khi tab này đang mở.",
            "Read-only data via ADB; refreshes every 1 second while this tab is open.",
        ));
        let selected_serial = self.selected_serial.clone();
        let monitor_matches_device = self
            .system_monitor
            .as_ref()
            .is_some_and(|monitor| Some(monitor.serial.as_str()) == selected_serial.as_deref());
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.busy && selected_serial.is_some(),
                    egui::Button::new(language.text("Làm mới ngay", "Refresh now")),
                )
                .clicked()
            {
                self.refresh_system_monitor();
            }
            if let Some(serial) = selected_serial.as_deref() {
                ui.label(format!("Serial: {serial}"));
            } else {
                ui.label(language.text(
                    "Hãy kết nối và chọn thiết bị ADB ở tab Thiết bị.",
                    "Connect and select an ADB device in the Devices tab.",
                ));
            }
        });

        if !monitor_matches_device {
            return;
        }
        let Some(monitor) = self.system_monitor.as_ref() else {
            return;
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.separator();
            ui.strong(language.text("Tổng quan", "Overview"));
            egui::Grid::new("system_monitor_overview")
                .num_columns(2)
                .striped(true)
                .show(ui, |ui| {
                    monitor_row(
                        ui,
                        language.text("Nhà sản xuất", "Manufacturer"),
                        &monitor.manufacturer,
                    );
                    monitor_row(ui, language.text("Model", "Model"), &monitor.model);
                    monitor_row(ui, language.text("Tên thiết bị", "Device"), &monitor.device);
                    monitor_row(ui, language.text("SoC", "SoC"), &monitor.soc);
                    monitor_row(ui, language.text("Bo mạch", "Board"), &monitor.board);
                    monitor_row(ui, language.text("Android", "Android"), &monitor.android);
                    monitor_row(
                        ui,
                        language.text("Bản vá bảo mật", "Security patch"),
                        &monitor.security_patch,
                    );
                    monitor_row(ui, language.text("ABI", "ABI"), &monitor.abi);
                    monitor_row(ui, language.text("Kernel", "Kernel"), &monitor.kernel);
                    monitor_row(
                        ui,
                        language.text("Số lõi CPU", "CPU cores"),
                        &monitor.cpu_cores,
                    );
                });

            ui.add_space(12.0);
            ui.strong(language.text("Tài nguyên", "Resources"));
            egui::Grid::new("system_monitor_resources")
                .num_columns(2)
                .striped(true)
                .show(ui, |ui| {
                    monitor_row(
                        ui,
                        "CPU",
                        &monitor
                            .cpu_percent
                            .map(|percent| format!("{percent:.1}%"))
                            .unwrap_or_else(|| {
                                language.text("Không khả dụng", "Unavailable").to_owned()
                            }),
                    );
                    monitor_row(
                        ui,
                        language.text("RAM khả dụng", "Available RAM"),
                        &format!(
                            "{} / {}",
                            format_bytes(monitor.ram_available.saturating_mul(1024)),
                            format_bytes(monitor.ram_total.saturating_mul(1024))
                        ),
                    );
                    monitor_row(
                        ui,
                        language.text("Bộ nhớ /data còn trống", "Free /data storage"),
                        &format!(
                            "{} / {}",
                            format_bytes(monitor.storage_available.saturating_mul(1024)),
                            format_bytes(monitor.storage_total.saturating_mul(1024))
                        ),
                    );
                    monitor_row(ui, language.text("Pin", "Battery"), &monitor.battery_level);
                    monitor_row(
                        ui,
                        language.text("Nhiệt độ pin", "Battery temperature"),
                        &monitor.battery_temperature,
                    );
                    monitor_row(
                        ui,
                        language.text("Trạng thái pin", "Battery status"),
                        battery_status_label(&monitor.battery_status, language),
                    );
                });
        });
    }

    fn show_debloat(&mut self, ui: &mut egui::Ui) {
        let language = self.language;
        ui.horizontal(|ui| {
            if ui
                .checkbox(
                    &mut self.show_system_packages,
                    language.text("Hiện cả ứng dụng hệ thống", "Show system apps"),
                )
                .changed()
            {
                self.refresh_packages();
            }
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(language.text("Tải danh sách", "Load packages")),
                )
                .clicked()
            {
                self.refresh_packages();
            }
        });
        egui::ScrollArea::vertical()
            .max_height(340.0)
            .show(ui, |ui| {
                for package in &self.packages {
                    if ui
                        .selectable_label(
                            self.selected_package.as_deref() == Some(package.as_str()),
                            package,
                        )
                        .clicked()
                    {
                        self.selected_package = Some(package.clone());
                    }
                }
            });
        if let Some(package) = self
            .selected_package
            .as_ref()
            .filter(|selected| !self.packages.contains(selected))
        {
            ui.label(format!(
                "{}: {package}. {}",
                language.text("Đã gỡ khỏi user 0", "Removed for user 0"),
                language.text(
                    "Chỉ có thể khôi phục nếu package còn trong firmware hệ thống; ứng dụng cài từ APK cần cài lại.",
                    "Restore is available only if the package remains in the system image; APK-installed apps must be reinstalled.",
                )
            ));
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.busy && self.selected_package.is_some(),
                    egui::Button::new(language.text("Vô hiệu hóa", "Disable")),
                )
                .clicked()
            {
                self.disable_package();
            }
            if ui
                .add_enabled(
                    !self.busy && self.selected_package.is_some(),
                    egui::Button::new(language.text("Gỡ user 0", "Uninstall for user 0")),
                )
                .clicked()
            {
                self.uninstall_package();
            }
            if ui
                .add_enabled(
                    !self.busy && self.selected_package.is_some(),
                    egui::Button::new(language.text("Khôi phục", "Restore")),
                )
                .clicked()
            {
                self.restore_package();
            }
        });
        ui.add_space(8.0);
        ui.label(
            language.text(
                "Mặc định chỉ liệt kê ứng dụng người dùng. Gỡ cho user 0 có thể xóa dữ liệu ứng dụng; ứng dụng tải về có thể cần cài APK lại. Vô hiệu hóa hoặc gỡ ứng dụng hệ thống có thể làm hỏng tính năng.",
                "Only user apps are listed by default. Uninstalling for user 0 may delete app data; downloaded apps may need to be reinstalled from an APK. Disabling or uninstalling system apps can break features.",
            ),
        );
    }

    fn show_files(&mut self, ui: &mut egui::Ui) {
        let language = self.language;
        ui.heading(language.text("Cài APK", "Install APK"));
        if ui
            .add_enabled(
                !self.busy,
                egui::Button::new(language.text("Chọn APK và cài đặt", "Select APK and install")),
            )
            .clicked()
        {
            self.install_apk();
        }
        ui.separator();
        ui.heading(language.text("ADB Sideload trong Recovery", "ADB sideload in Recovery"));
        ui.label(language.text(
            "Vào Recovery, chọn Apply update, rồi Apply from ADB. Sau đó chọn thiết bị recovery/sideload ở tab Thiết bị.",
            "Enter Recovery, choose Apply update, then Apply from ADB. Then select the recovery/sideload device in the Devices tab.",
        ));
        if ui
            .add_enabled(
                !self.busy,
                egui::Button::new(language.text(
                    "Chọn ZIP và sideload",
                    "Choose ZIP and sideload",
                )),
            )
            .clicked()
        {
            self.request_adb_sideload();
        }
        ui.separator();
        ui.heading(language.text("Truyền tệp qua ADB", "Transfer files via ADB"));
        ui.horizontal(|ui| {
            if ui
                .button(language.text("Chọn tệp", "Choose file"))
                .clicked()
            {
                self.local_file = FileDialog::new().pick_file();
            }
            ui.label(
                self.local_file
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| {
                        language
                            .text("Chưa chọn tệp", "No file selected")
                            .to_owned()
                    }),
            );
        });
        ui.horizontal(|ui| {
            ui.label(language.text("Đường dẫn trên thiết bị:", "Device path:"));
            ui.text_edit_singleline(&mut self.remote_path);
        });
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.busy && self.local_file.is_some(),
                    egui::Button::new(
                        language.text("Gửi tệp lên điện thoại", "Push file to phone"),
                    ),
                )
                .clicked()
            {
                self.push_file();
            }
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(
                        language.text("Tải tệp về máy tính", "Pull file to computer"),
                    ),
                )
                .clicked()
            {
                self.pull_file();
            }
        });
        ui.label(language.text(
            "Các thao tác yêu cầu thiết bị ADB đã được xác thực.",
            "ADB actions require an authorized device.",
        ));
    }

    fn show_diagnostics(&mut self, ui: &mut egui::Ui) {
        let language = self.language;
        ui.heading(language.text("Chẩn đoán cơ bản", "Basic diagnostics"));
        ui.separator();
        ui.heading(language.text("Chiếu và điều khiển màn hình", "Screen mirror and control"));
        ui.label(language.text(
            "Scrcpy đầy đủ dùng H.264, độ trễ thấp và điều khiển chuột/bàn phím đầy đủ.",
            "Full scrcpy uses H.264, low latency, and full mouse/keyboard control.",
        ));
        if !self.scrcpy_available {
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(language.text(
                        "Chuẩn bị scrcpy nhúng",
                        "Prepare embedded scrcpy",
                    )),
                )
                .clicked()
            {
                self.install_scrcpy();
            }
        } else {
            egui::Grid::new("scrcpy_full_options")
                .num_columns(2)
                .show(ui, |ui| {
                    ui.label(language.text("Kích thước tối đa", "Maximum size"));
                    ui.text_edit_singleline(&mut self.scrcpy_max_size);
                    ui.end_row();
                    ui.label(language.text("Bitrate (Mbps)", "Bitrate (Mbps)"));
                    ui.text_edit_singleline(&mut self.scrcpy_bitrate);
                    ui.end_row();
                    ui.label(language.text("FPS tối đa", "Maximum FPS"));
                    ui.text_edit_singleline(&mut self.scrcpy_max_fps);
                    ui.end_row();
                });
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut self.scrcpy_fullscreen,
                    language.text("Toàn màn hình", "Fullscreen"),
                );
                ui.checkbox(
                    &mut self.scrcpy_always_on_top,
                    language.text("Luôn nổi", "Always on top"),
                );
                ui.checkbox(
                    &mut self.scrcpy_turn_screen_off,
                    language.text("Tắt màn hình máy", "Turn device screen off"),
                );
            });
            if ui
                .add_enabled(
                    !self.busy && self.selected_serial.is_some(),
                    egui::Button::new(language.text(
                        "Chiếu scrcpy đầy đủ",
                        "Mirror with full scrcpy",
                    )),
                )
                .clicked()
            {
                self.launch_scrcpy();
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(language.text("Điều khiển native:", "Native controls:"));
            for (label_vi, label_en, keycode) in [
                ("Quay lại", "Back", 4),
                ("Trang chủ", "Home", 3),
                ("Đa nhiệm", "Overview", 187),
                ("Nguồn", "Power", 26),
                ("Âm lượng +", "Volume +", 24),
                ("Âm lượng -", "Volume -", 25),
            ] {
                if ui
                    .add_enabled(
                        !self.busy && self.selected_serial.is_some(),
                        egui::Button::new(language.text(label_vi, label_en)),
                    )
                    .clicked()
                {
                    self.send_android_key(label_en, keycode);
                }
            }
        });
        ui.separator();
        ui.label(language.text(
            "Fallback nội bộ (ảnh PNG định kỳ):",
            "Internal fallback (periodic PNG screenshots):",
        ));
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.busy && self.selected_serial.is_some(),
                    egui::Button::new(if self.screen_mirror_active {
                        language.text("Dừng chiếu", "Stop mirroring")
                    } else {
                        language.text("Bắt đầu chiếu", "Start mirroring")
                    }),
                )
                .clicked()
            {
                self.screen_mirror_active = !self.screen_mirror_active;
                if self.screen_mirror_active {
                    self.refresh_screen_mirror_frame();
                }
            }
            ui.text_edit_singleline(&mut self.screen_mirror_key_text);
            if ui
                .add_enabled(
                    !self.busy
                        && self.screen_mirror_active
                        && !self.screen_mirror_key_text.trim().is_empty(),
                    egui::Button::new(language.text("Gửi văn bản", "Send text")),
                )
                .clicked()
            {
                self.send_screen_text();
            }
        });
        if let Some(frame) = self.screen_mirror_frame.as_ref() {
            if let Ok(image) = image::load_from_memory(frame) {
                let image = image.to_rgba8();
                let (width, height) = image.dimensions();
                self.screen_mirror_size = [width as usize, height as usize];
                let texture = ui.ctx().load_texture(
                    "native-screen-mirror",
                    egui::ColorImage::from_rgba_unmultiplied(
                        [width as usize, height as usize],
                        image.as_raw(),
                    ),
                    egui::TextureOptions::LINEAR,
                );
                let available = ui.available_width().min(720.0);
                let aspect = height as f32 / width as f32;
                let response = ui.add(
                    egui::Image::new(&texture)
                        .fit_to_exact_size(egui::vec2(available, available * aspect))
                        .sense(egui::Sense::click()),
                );
                if response.clicked() {
                    if let Some(position) = response.interact_pointer_pos() {
                        let x = ((position.x - response.rect.min.x) / response.rect.width()
                            * width as f32) as u32;
                        let y = ((position.y - response.rect.min.y) / response.rect.height()
                            * height as f32) as u32;
                        self.send_screen_tap(x, y);
                    }
                }
            } else {
                ui.colored_label(
                    egui::Color32::RED,
                    language.text(
                        "Không thể giải mã khung hình PNG.",
                        "Could not decode the PNG frame.",
                    ),
                );
            }
        }
        ui.separator();
        if ui
            .add_enabled(
                !self.busy,
                egui::Button::new(language.text(
                    "Lưu logcat (500 dòng gần nhất)",
                    "Save logcat (last 500 lines)",
                )),
            )
            .clicked()
        {
            self.save_logcat();
        }
        if ui
            .add_enabled(
                !self.busy,
                egui::Button::new(language.text("Chụp màn hình thiết bị", "Capture screenshot")),
            )
            .clicked()
        {
            self.capture_screenshot();
        }
        ui.label(language.text(
            "Logcat và ảnh chụp có thể chứa thông tin riêng tư; hãy xem lại trước khi chia sẻ.",
            "Logs and screenshots may contain private information; review them before sharing.",
        ));
        if !self.last_output.is_empty() {
            ui.separator();
            ui.label(&self.last_output);
        }
    }

    fn show_tweaks(&mut self, ui: &mut egui::Ui) {
        let language = self.language;
        ui.heading(language.text("Các thiết lập Android phổ biến", "Common Android settings"));
        ui.label(language.text(
            "Có thể khác tác dụng theo phiên bản Android; thao tác yêu cầu xác nhận.",
            "Effects vary by Android version; these actions require confirmation.",
        ));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(
                        language.text("Giảm animation xuống 0.5x", "Set animations to 0.5x"),
                    ),
                )
                .clicked()
            {
                self.request_animations("0.5");
            }
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(
                        language.text("Đặt lại animation về 1x", "Reset animations to 1x"),
                    ),
                )
                .clicked()
            {
                self.request_animations("1.0");
            }
        });
    }

    fn show_mtp(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| self.show_mtp_contents(ui));
    }

    fn show_mtp_contents(&mut self, ui: &mut egui::Ui) {
        let language = self.language;
        ui.heading(language.text(
            "Đọc thông tin và duyệt tệp qua MTP",
            "Read device info and browse files via MTP",
        ));
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(language.text("Quét thiết bị MTP", "Scan for MTP devices")),
                )
                .clicked()
            {
                self.refresh_mtp_devices();
            }
        });
        ui.label(language.text(
            "MTP không cần bật USB debugging. Mở khóa điện thoại và chọn “Truyền tệp” trên thông báo USB.",
            "MTP does not require USB debugging. Unlock your phone and select “File transfer” in the USB notification.",
        ));
        ui.separator();
        let previous_device = self.selected_mtp_device;
        ui.horizontal(|ui| {
            ui.label(language.text("Thiết bị:", "Device:"));
            let selected_label = self
                .selected_mtp_device
                .and_then(|index| self.mtp_devices.get(index))
                .map(|device| device.label.clone())
                .unwrap_or_else(|| {
                    language
                        .text("Chưa tìm thấy thiết bị MTP", "No MTP device found")
                        .to_owned()
                });
            egui::ComboBox::from_id_salt("mtp_device_select")
                .selected_text(selected_label)
                .show_ui(ui, |ui| {
                    for (index, device) in self.mtp_devices.iter().enumerate() {
                        let label = format!(
                            "{} ({:04X}:{:04X})",
                            device.label, device.vendor_id, device.product_id
                        );
                        ui.selectable_value(&mut self.selected_mtp_device, Some(index), label);
                    }
                });
            if ui
                .add_enabled(
                    !self.busy && self.selected_mtp_device.is_some(),
                    egui::Button::new(
                        language.text("Đọc thông tin MTP / bộ nhớ", "Read MTP info / storage"),
                    ),
                )
                .clicked()
            {
                self.connect_mtp();
            }
        });
        if previous_device != self.selected_mtp_device {
            self.mtp_storages.clear();
            self.selected_mtp_storage = None;
            self.mtp_path.clear();
            self.mtp_entries.clear();
            self.selected_mtp_entry = None;
            self.mtp_device_info = None;
        }
        if let Some(info) = &self.mtp_device_info {
            egui::Grid::new("mtp_device_report")
                .num_columns(2)
                .striped(true)
                .show(ui, |ui| {
                    for (label, value) in [
                        (
                            language.text("Hãng (MTP)", "Manufacturer (MTP)"),
                            &info.manufacturer,
                        ),
                        ("Model (MTP)", &info.model),
                        (
                            language.text("Phiên bản thiết bị (MTP)", "Device version (MTP)"),
                            &info.device_version,
                        ),
                        ("Serial (MTP)", &info.serial_number),
                    ] {
                        ui.label(label);
                        ui.label(if value.is_empty() {
                            language.text("Thiết bị không cung cấp", "Not provided by device")
                        } else {
                            value
                        });
                        ui.end_row();
                    }
                    if let Some(device) = self
                        .selected_mtp_device
                        .and_then(|index| self.mtp_devices.get(index))
                    {
                        ui.label("USB VID:PID");
                        ui.label(format!(
                            "{:04X}:{:04X}",
                            device.vendor_id, device.product_id
                        ));
                        ui.end_row();
                    }
                });
            ui.label(language.text(
                "MTP chỉ trả về thông tin thiết bị/bộ nhớ mà điện thoại công khai; phiên bản MTP không nhất thiết là phiên bản Android.",
                "MTP only exposes information the phone publishes; its version is not necessarily the Android version.",
            ));
        }
        if !self.mtp_storages.is_empty() {
            let previous_storage = self.selected_mtp_storage;
            let selected_label = self
                .selected_mtp_storage
                .and_then(|index| self.mtp_storages.get(index))
                .map(|storage| storage.label.clone())
                .unwrap_or_else(|| language.text("Chọn bộ nhớ", "Select storage").to_owned());
            egui::ComboBox::from_id_salt("mtp_storage_select")
                .selected_text(selected_label)
                .show_ui(ui, |ui| {
                    for storage in &self.mtp_storages {
                        ui.selectable_value(
                            &mut self.selected_mtp_storage,
                            Some(storage.index),
                            format!(
                                "{} — {} {} / {}",
                                storage.label,
                                language.text("Còn", "Free"),
                                format_bytes(storage.free_space),
                                format_bytes(storage.total_capacity)
                            ),
                        );
                    }
                });
            if previous_storage != self.selected_mtp_storage {
                if let (Some(location_id), Some(storage_index)) = (
                    self.selected_mtp_device
                        .and_then(|index| self.mtp_devices.get(index))
                        .map(|device| device.location_id),
                    self.selected_mtp_storage,
                ) {
                    self.mtp_path.clear();
                    self.mtp_entries.clear();
                    self.refresh_mtp_folder(location_id, storage_index, Vec::new());
                }
            }
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !self.busy && !self.mtp_path.is_empty(),
                        egui::Button::new(language.text("Lên thư mục cha", "Parent folder")),
                    )
                    .clicked()
                {
                    self.go_up_mtp_folder();
                }
                if ui
                    .add_enabled(
                        !self.busy,
                        egui::Button::new(language.text("Làm mới thư mục", "Refresh folder")),
                    )
                    .clicked()
                {
                    if let (Some(location_id), Some(storage_index)) = (
                        self.selected_mtp_device
                            .and_then(|index| self.mtp_devices.get(index))
                            .map(|device| device.location_id),
                        self.selected_mtp_storage,
                    ) {
                        self.refresh_mtp_folder(location_id, storage_index, self.mtp_path.clone());
                    }
                }
                ui.label(format!(
                    "/{}",
                    self.mtp_path
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join("/")
                ));
            });
            egui::ScrollArea::vertical()
                .max_height(230.0)
                .show(ui, |ui| {
                    egui::Grid::new("mtp_entries")
                        .num_columns(3)
                        .striped(true)
                        .show(ui, |ui| {
                            ui.strong(language.text("Tên", "Name"));
                            ui.strong(language.text("Loại", "Type"));
                            ui.strong(language.text("Kích thước", "Size"));
                            ui.end_row();
                            for entry in &self.mtp_entries {
                                let label = if entry.is_folder {
                                    format!("[DIR] {}", entry.name)
                                } else {
                                    entry.name.clone()
                                };
                                ui.selectable_value(
                                    &mut self.selected_mtp_entry,
                                    Some(entry.name.clone()),
                                    label,
                                );
                                ui.label(if entry.is_folder {
                                    language.text("Thư mục", "Folder")
                                } else {
                                    language.text("Tệp", "File")
                                });
                                ui.label(if entry.is_folder {
                                    String::new()
                                } else {
                                    format_bytes(entry.size)
                                });
                                ui.end_row();
                            }
                        });
                });
            let selected_entry = self
                .selected_mtp_entry
                .as_ref()
                .and_then(|name| self.mtp_entries.iter().find(|entry| &entry.name == name));
            let selected_is_folder = selected_entry.is_some_and(|entry| entry.is_folder);
            let selected_is_file = selected_entry.is_some_and(|entry| !entry.is_folder);
            let can_upload = self
                .selected_mtp_storage
                .and_then(|index| self.mtp_storages.get(index))
                .is_some_and(|storage| storage.is_writable);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !self.busy && selected_is_folder,
                        egui::Button::new(language.text("Mở thư mục", "Open folder")),
                    )
                    .clicked()
                {
                    self.open_selected_mtp_folder();
                }
                if ui
                    .add_enabled(
                        !self.busy && selected_is_file,
                        egui::Button::new(language.text("Tải tệp về máy tính", "Download file")),
                    )
                    .clicked()
                {
                    self.transfer_mtp_file(false);
                }
                if ui
                    .add_enabled(
                        !self.busy && can_upload,
                        egui::Button::new(language.text("Gửi tệp lên đây", "Upload file here")),
                    )
                    .clicked()
                {
                    self.transfer_mtp_file(true);
                }
            });
        }
        ui.separator();
        ui.heading(language.text("Đọc Samsung Download Mode", "Read Samsung Download Mode"));
        ui.label(language.text(
            "Không dùng ADB. Điện thoại cần đang ở Download Mode và Windows phải tạo cổng COM USB Samsung (Samsung USB Driver). Đọc PIT không khởi động lại; nút thoát sẽ yêu cầu khởi động lại bình thường.",
            "Does not use ADB. The phone must be in Download Mode and Windows must expose a Samsung USB COM port. Reading the PIT does not reboot; the exit button requests a normal reboot.",
        ));
        let previous_download_port = self.selected_download_port;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(
                        language.text("Quét cổng COM Samsung", "Scan Samsung COM ports"),
                    ),
                )
                .clicked()
            {
                self.refresh_download_ports();
            }
            let selected_label = self
                .selected_download_port
                .and_then(|index| self.download_ports.get(index))
                .map(|port| port.label.clone())
                .unwrap_or_else(|| {
                    language
                        .text("Không tìm thấy cổng Samsung", "No Samsung port found")
                        .to_owned()
                });
            egui::ComboBox::from_id_salt("download_mode_port")
                .selected_text(selected_label)
                .show_ui(ui, |ui| {
                    for (index, port) in self.download_ports.iter().enumerate() {
                        ui.selectable_value(
                            &mut self.selected_download_port,
                            Some(index),
                            &port.label,
                        );
                    }
                });
            if ui
                .add_enabled(
                    !self.busy && self.selected_download_port.is_some(),
                    egui::Button::new(language.text("Đọc Download Mode", "Read Download Mode")),
                )
                .clicked()
            {
                self.read_download_mode();
            }
            if ui
                .add_enabled(
                    !self.busy && self.selected_download_port.is_some(),
                    egui::Button::new(language.text("Thoát Download Mode", "Exit Download Mode")),
                )
                .clicked()
            {
                self.request_exit_download_mode();
            }
            if ui
                .add_enabled(
                    !self.busy && self.selected_download_port.is_some(),
                    egui::Button::new(language.text("Buộc EUB", "Force EUB")),
                )
                .clicked()
            {
                self.request_force_eub_mode();
            }
        });
        if self.download_ports.is_empty() {
            ui.label(language.text(
                "Nếu không thấy cổng COM, hãy cài Samsung USB Driver, kiểm tra cáp/chế độ Download Mode rồi quét lại. Không cần đổi driver bằng Zadig.",
                "If no COM port appears, install the Samsung USB Driver, check the cable and Download Mode, then scan again. Do not replace the driver with Zadig.",
            ));
        }
        if previous_download_port != self.selected_download_port {
            self.download_report = None;
        }
        if let Some(report) = &self.download_report {
            egui::Grid::new("download_mode_report")
                .num_columns(2)
                .striped(true)
                .show(ui, |ui| {
                    for (label, value) in [
                        (language.text("Cổng", "Port"), report.port_name.clone()),
                        (
                            language.text("Phiên bản giao thức", "Protocol version"),
                            report.protocol_version.to_string(),
                        ),
                        ("COM_TAR2 (PIT)", report.com_tar2.clone()),
                        ("CPU bootloader ID (PIT)", report.cpu_bootloader_id.clone()),
                        (
                            language.text("Số phân vùng trong PIT", "PIT partitions"),
                            report.partitions.len().to_string(),
                        ),
                    ] {
                        ui.label(label);
                        ui.label(value);
                        ui.end_row();
                    }
                });
            ui.label(language.text(
                "PIT mô tả bố cục phân vùng, không chứa phiên bản Android hay bản vá bảo mật. Mã/ID được hiển thị nguyên dạng, không suy đoán thành chipset hoặc loại UFS.",
                "PIT describes the partition layout; it does not contain Android version or security patch data. IDs are shown as reported, not inferred as chipset or UFS model.",
            ));
            egui::ScrollArea::vertical()
                .max_height(240.0)
                .show(ui, |ui| {
                    egui::Grid::new("download_mode_pit")
                        .num_columns(4)
                        .striped(true)
                        .show(ui, |ui| {
                            ui.strong(language.text("Phân vùng", "Partition"));
                            ui.strong(language.text("Loại binary", "Binary type"));
                            ui.strong(language.text("Loại thiết bị", "Device type"));
                            ui.strong(language.text("Kích thước PIT", "PIT size"));
                            ui.end_row();
                            for partition in &report.partitions {
                                ui.label(if partition.name.is_empty() {
                                    "(không tên)"
                                } else {
                                    &partition.name
                                });
                                ui.label(&partition.binary_type);
                                ui.label(&partition.device_type);
                                ui.label(format_bytes(partition.size_bytes()));
                                ui.end_row();
                            }
                        });
                });
        }

        ui.separator();
        ui.heading(language.text(
            "Khôi phục Exynos EUB Mode (04E8:1234)",
            "Exynos EUB Mode Recovery (04E8:1234)",
        ));
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(language.text("Quét thiết bị EUB", "Scan EUB devices")),
                )
                .clicked()
            {
                self.refresh_eub_devices();
            }

            let selected_eub = self
                .selected_eub_device
                .and_then(|idx| self.eub_devices.get(idx))
                .map(|dev| dev.label.clone())
                .unwrap_or_else(|| {
                    language
                        .text("Chưa có thiết bị EUB", "No EUB device")
                        .to_owned()
                });

            egui::ComboBox::from_id_salt("eub_device_select")
                .selected_text(selected_eub)
                .show_ui(ui, |ui| {
                    for (idx, dev) in self.eub_devices.iter().enumerate() {
                        let text = format!(
                            "{} ({:04X}:{:04X} - Addr {})",
                            dev.label, dev.vid, dev.pid, dev.device_address
                        );
                        ui.selectable_value(&mut self.selected_eub_device, Some(idx), text);
                    }
                });
        });

        ui.horizontal(|ui| {
            ui.label(language.text("Tên stage:", "Stage name:"));
            ui.add(egui::TextEdit::singleline(&mut self.eub_stage_name).desired_width(80.0));
            ui.label(language.text("Địa chỉ tải (Hex):", "Load addr (Hex):"));
            ui.add(egui::TextEdit::singleline(&mut self.eub_load_addr).desired_width(100.0));

            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(language.text("Thêm tệp Stage (.bin)", "Add Stage file")),
                )
                .clicked()
            {
                self.add_eub_stage();
            }
            if ui
                .add_enabled(
                    !self.busy && !self.eub_stages.is_empty(),
                    egui::Button::new(language.text("Xóa danh sách", "Clear stages")),
                )
                .clicked()
            {
                self.eub_stages.clear();
            }
        });

        for stage in &self.eub_stages {
            ui.label(format!(
                "• {} @ 0x{:08X} ({})",
                stage.name,
                stage.load_addr,
                stage.file_path.display()
            ));
        }

        if ui
            .add_enabled(
                !self.busy && self.selected_eub_device.is_some() && !self.eub_stages.is_empty(),
                egui::Button::new(language.text("Nạp chuỗi khởi động EUB", "Run EUB recovery")),
            )
            .clicked()
        {
            self.run_eub_recovery();
        }

        if !self.eub_output.is_empty() {
            ui.label(&self.eub_output);
        }
    }

    fn show_advanced(&mut self, ui: &mut egui::Ui) {
        let language = self.language;
        ui.heading("Fastboot");
        if ui
            .add_enabled(
                !self.busy,
                egui::Button::new(
                    language.text("Kiểm tra thiết bị Fastboot", "Check Fastboot devices"),
                ),
            )
            .clicked()
        {
            self.check_fastboot();
        }
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(language.text(
                        "Đọc thông tin Fastboot",
                        "Read Fastboot information",
                    )),
                )
                .clicked()
            {
                self.read_fastboot_info();
            }
            ui.add_space(8.0);
            ui.strong(language.text("Thao tác sửa đổi Fastboot", "Fastboot modification actions"));
            ui.colored_label(
                egui::Color32::RED,
                language.text(
                    "Flash/erase có thể xóa dữ liệu hoặc làm máy không khởi động được. Chỉ thao tác nếu bạn có firmware tương thích.",
                    "Flash/erase can destroy data or brick the device. Only proceed with compatible firmware.",
                ),
            );
            ui.horizontal_wrapped(|ui| {
                for (target, label) in [
                    ("system", language.text("Khởi động hệ thống", "Reboot system")),
                    ("bootloader", language.text("Vào bootloader", "Reboot bootloader")),
                    ("recovery", language.text("Vào recovery", "Reboot recovery")),
                ] {
                    if ui
                        .add_enabled(!self.busy, egui::Button::new(label))
                        .clicked()
                    {
                        self.request_fastboot_reboot(target);
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label(language.text("Partition:", "Partition:"));
                ui.text_edit_singleline(&mut self.fastboot_partition);
                ui.label(language.text("Slot:", "Slot:"));
                ui.text_edit_singleline(&mut self.fastboot_slot);
            });
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!self.busy, egui::Button::new(language.text("Set active slot", "Set active slot")))
                    .clicked()
                {
                    self.request_fastboot_set_slot();
                }
                if ui
                    .add_enabled(!self.busy, egui::Button::new(language.text("Erase partition", "Erase partition")))
                    .clicked()
                {
                    self.request_fastboot_erase();
                }
                if ui
                    .add_enabled(!self.busy, egui::Button::new(language.text("Chọn ảnh flash", "Choose flash image")))
                    .clicked()
                {
                    self.fastboot_flash_file = FileDialog::new()
                        .add_filter("Boot/image files", &["img", "bin"])
                        .pick_file();
                }
                if ui
                    .add_enabled(
                        !self.busy && self.fastboot_flash_file.is_some(),
                        egui::Button::new(language.text("Flash partition", "Flash partition")),
                    )
                    .clicked()
                {
                    self.request_fastboot_flash();
                }
            });
            if let Some(path) = &self.fastboot_flash_file {
                ui.label(path.display().to_string());
            }
        if !self.fastboot_output.is_empty() {
            ui.label(&self.fastboot_output);
        }
        ui.separator();
        ui.heading(language.text("Kiểm tra quyền root", "Check root access"));
        if ui
            .add_enabled(
                !self.busy,
                egui::Button::new(language.text("Kiểm tra su", "Check su")),
            )
            .clicked()
        {
            self.check_root();
        }
        if !self.root_output.is_empty() {
            ui.label(&self.root_output);
        }
        ui.separator();
        ui.heading(language.text("MTP cho Samsung / Windows", "MTP for Samsung / Windows"));
        if ui
            .button(language.text("Mở This PC để truy cập MTP", "Open This PC for MTP access"))
            .clicked()
        {
            self.open_mtp();
        }
        ui.label(language.text(
            "MTP dùng Windows Explorer, không phải ADB. Mở khóa điện thoại và chọn “Truyền tệp / Android Auto” trên thông báo USB; Samsung có thể yêu cầu xác nhận quyền truy cập dữ liệu.",
            "MTP uses Windows Explorer, not ADB. Unlock the phone and select “File transfer / Android Auto” in the USB notification; Samsung may ask you to allow data access.",
        ));
        ui.add_space(8.0);
        ui.colored_label(
            egui::Color32::from_rgb(150, 65, 20),
            language.text(
                "Ứng dụng không mở khóa bootloader, flash firmware/recovery hay chạy lệnh root tùy ý. Các thao tác đó có thể xóa dữ liệu hoặc làm thiết bị không khởi động được.",
                "This app does not unlock bootloaders, flash firmware/recovery, or run arbitrary root commands. Those actions can erase data or brick a device.",
            ),
        );
    }

    fn show_confirmation(&mut self, ctx: &egui::Context) {
        let language = self.language;
        let Some(action) = self.pending_action.clone() else {
            return;
        };
        let (title, message) = match &action {
            PendingAction::DisablePackage { package, .. } => (
                language.text("Xác nhận vô hiệu hóa", "Confirm disable"),
                language
                    .text(
                        "Vô hiệu hóa {package} cho user hiện tại?\n\nỨng dụng có thể liên quan đến chức năng khác. Bạn có thể dùng “Khôi phục” nếu gặp sự cố.",
                        "Disable {package} for the current user?\n\nThis app may be required by other features. Use “Restore” if problems occur.",
                    )
                    .replace("{package}", package),
            ),
            PendingAction::UninstallPackage { package, .. } => (
                language.text("Xác nhận gỡ cài đặt", "Confirm uninstall"),
                language
                    .text(
                        "Gỡ {package} chỉ cho user 0?\n\nThao tác này có thể xóa dữ liệu ứng dụng. Ứng dụng hệ thống thường có thể khôi phục; ứng dụng cài từ APK có thể cần cài lại. Hãy chắc chắn bạn đã chọn đúng package.",
                        "Uninstall {package} for user 0 only?\n\nThis may delete the app's data. System apps can often be restored; apps installed from an APK may need to be reinstalled. Make sure you selected the correct package.",
                    )
                    .replace("{package}", package),
            ),
            PendingAction::SetAnimations { value, .. } => (
                language.text("Xác nhận tinh chỉnh", "Confirm setting change"),
                format!(
                    "{} {value}x?",
                    language.text("Đặt các hiệu ứng chuyển động thành", "Set animation scales to")
                ),
            ),
            PendingAction::Reboot { mode, .. } => (
                language.text("Xác nhận khởi động lại", "Confirm reboot"),
                format!(
                    "{} {}?\n\n{}",
                    language.text("Gửi lệnh reboot vào", "Send reboot command to"),
                    mode.label(language),
                    mode.warning(language)
                ),
            ),
            PendingAction::SoftReboot { .. } => (
                language.text("Xác nhận khởi động mềm", "Confirm soft reboot"),
                language.text(
                    "Khởi động lại Android framework (zygote). Các ứng dụng đang chạy có thể bị đóng; một số máy yêu cầu quyền cao hơn và có thể từ chối lệnh.",
                    "Restart the Android framework (zygote). Running apps may close; some devices require elevated privileges and may reject the command.",
                ).to_owned(),
            ),
            PendingAction::FastbootReboot { target, .. } => (
                language.text("Xác nhận reboot Fastboot", "Confirm Fastboot reboot"),
                format!(
                    "{} {}?",
                    language.text("Gửi lệnh Fastboot reboot vào", "Send Fastboot reboot to"),
                    target
                ),
            ),
            PendingAction::FastbootSetSlot { slot, .. } => (
                language.text("Xác nhận đổi slot", "Confirm slot change"),
                format!(
                    "{} slot {slot}?\n\n{}",
                    language.text("Đặt active slot thành", "Set the active slot to"),
                    language.text(
                        "Máy có thể không khởi động được nếu slot không hợp lệ.",
                        "The device may fail to boot if the slot is invalid.",
                    ),
                ),
            ),
            PendingAction::FastbootErase { partition, .. } => (
                language.text("Xác nhận erase partition", "Confirm partition erase"),
                format!(
                    "Fastboot erase partition “{partition}”?\n\n{}",
                    language.text(
                        "Thao tác có thể xóa dữ liệu firmware và làm máy không khởi động được.",
                        "This can erase firmware data and make the device unbootable.",
                    ),
                ),
            ),
            PendingAction::FastbootFlash { partition, path, .. } => (
                language.text("Xác nhận flash partition", "Confirm partition flash"),
                format!(
                    "Fastboot flash “{partition}” bằng:\n{}\n\n{}",
                    path.display(),
                    language.text(
                        "Thao tác ghi phân vùng có thể brick máy. Chỉ tiếp tục khi file phù hợp với chính xác model và bootloader.",
                        "This writes a partition and may brick the device. Continue only with a file matching the exact model and bootloader.",
                    ),
                ),
            ),
            PendingAction::AdbSideload { path, .. } => (
                language.text("Xác nhận ADB sideload", "Confirm ADB sideload"),
                format!(
                    "{}:\n{}\n\n{}",
                    language.text(
                        "Gửi gói cập nhật qua sideload",
                        "Sideload update package",
                    ),
                    path.display(),
                    language.text(
                        "Gói không tương thích hoặc bị sửa đổi có thể xóa dữ liệu hoặc làm máy không khởi động được.",
                        "An incompatible or modified package can erase data or make the device unbootable.",
                    ),
                ),
            ),
            PendingAction::ExitDownloadMode { .. } => (
                language.text("Thoát Download Mode?", "Exit Download Mode?"),
                language.text(
                    "Điện thoại sẽ được yêu cầu khởi động lại bình thường. Thao tác này không flash hoặc ghi dữ liệu.",
                    "The phone will be asked to reboot normally. This does not flash or write data.",
                ).to_owned(),
            ),
            PendingAction::ForceEubMode { .. } => (
                language.text("Buộc vào Exynos EUB Mode?", "Force Exynos EUB Mode?"),
                language.text(
                    "Thiết bị Samsung Exynos sẽ thoát Download Mode và chuyển sang chế độ BootROM EUB (04E8:1234). Máy sẽ màn hình đen cho đến khi nạp stage hoặc rút cáp/khởi động lại cứng.",
                    "The Samsung Exynos device will leave Download Mode and enter BootROM EUB mode (04E8:1234). The screen will stay black until stages are flashed or force-rebooted.",
                ).to_owned(),
            ),
        };
        let mut confirmed = false;
        let mut cancelled = false;
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(message);
                ui.horizontal(|ui| {
                    confirmed = ui.button(language.text("Xác nhận", "Confirm")).clicked();
                    cancelled = ui.button(language.text("Hủy", "Cancel")).clicked();
                });
            });
        if confirmed {
            self.pending_action = None;
            self.confirm_pending_action(action);
        } else if cancelled {
            self.pending_action = None;
        }
    }
}

impl eframe::App for DroidDeskApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.collect_task_result();
        if self.screen_mirror_active
            && self.tab == Tab::Diagnostics
            && !self.busy
            && self
                .screen_mirror_last_refresh
                .is_some_and(|last| last.elapsed() >= Duration::from_secs(1))
        {
            self.refresh_screen_mirror_frame();
        } else if self.screen_mirror_active
            && self.tab == Tab::Diagnostics
            && !self.busy
            && self.screen_mirror_last_refresh.is_none()
        {
            self.refresh_screen_mirror_frame();
        }
        if self.tab == Tab::Monitor && !self.busy {
            if let Some(serial) = self.selected_serial.as_deref() {
                let same_device = self.monitor_requested_serial.as_deref() == Some(serial);
                let recently_requested = self
                    .monitor_last_requested
                    .is_some_and(|last| last.elapsed() < Duration::from_secs(1));
                if !same_device || !recently_requested {
                    self.refresh_system_monitor();
                }
            }
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            let language = self.language;
            ui.horizontal(|ui| {
                ui.heading("MyAndroidKit");
                ui.label(language.text(
                    "Công cụ quản lý Android qua ADB / Fastboot",
                    "Android management via ADB / Fastboot",
                ));
                egui::ComboBox::from_id_salt("language_select")
                    .selected_text(language.label())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.language, Language::Vietnamese, "Tiếng Việt");
                        ui.selectable_value(&mut self.language, Language::English, "English");
                    });
            });
            ui.horizontal_wrapped(|ui| {
                for (tab, label) in [
                    (Tab::Devices, language.text("Thiết bị", "Devices")),
                    (Tab::Monitor, language.text("Giám sát", "Monitor")),
                    (Tab::Debloat, "Debloat"),
                    (Tab::Files, language.text("APK & tệp", "APK & files")),
                    (Tab::Diagnostics, language.text("Chẩn đoán", "Diagnostics")),
                    (Tab::Tweaks, language.text("Tinh chỉnh", "Tweaks")),
                    (Tab::Mtp, "MTP / Download"),
                    (Tab::Advanced, language.text("Nâng cao", "Advanced")),
                ] {
                    if ui.selectable_label(self.tab == tab, label).clicked() {
                        self.tab = tab;
                    }
                }
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    match self.tab {
                        Tab::Devices => self.show_devices(ui),
                        Tab::Monitor => self.show_system_monitor(ui),
                        Tab::Debloat => self.show_debloat(ui),
                        Tab::Files => self.show_files(ui),
                        Tab::Diagnostics => self.show_diagnostics(ui),
                        Tab::Tweaks => self.show_tweaks(ui),
                        Tab::Mtp => self.show_mtp(ui),
                        Tab::Advanced => self.show_advanced(ui),
                    }
                });
            ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                ui.separator();
                if self.status_is_error {
                    ui.colored_label(egui::Color32::RED, &self.status);
                } else {
                    ui.label(&self.status);
                }
            });
        });
        self.show_confirmation(ctx);
        if self.busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

fn translated_task_label(language: Language, label: &str) -> String {
    if language == Language::Vietnamese {
        return label.to_owned();
    }

    if let Some(package) = label
        .strip_prefix("gỡ cài đặt ")
        .and_then(|value| value.strip_suffix(" cho user 0"))
    {
        return format!("uninstall {package} for user 0");
    }

    for (vietnamese, english) in [
        ("vô hiệu hóa ", "disable "),
        ("gỡ cài đặt ", "uninstall "),
        ("khôi phục ", "restore "),
    ] {
        if let Some(value) = label.strip_prefix(vietnamese) {
            return format!("{english}{value}");
        }
    }

    match label {
        "quét thiết bị ADB" => "scan ADB devices".to_owned(),
        "tải và cài scrcpy đầy đủ" => "download and install full scrcpy".to_owned(),
        "tải và cài scrcpy" => "download and install scrcpy".to_owned(),
        "đọc tài nguyên và thông tin thiết bị" => {
            "read device resources and information".to_owned()
        }
        "tải và cài Android Platform Tools từ Google" => {
            "download and install Android Platform Tools from Google".to_owned()
        }
        "tải danh sách ứng dụng" => "load app list".to_owned(),
        "cài APK" => "install APK".to_owned(),
        "gửi tệp" => "push file".to_owned(),
        "tải tệp" => "pull file".to_owned(),
        "lưu logcat" => "save logcat".to_owned(),
        "chụp màn hình" => "capture screenshot".to_owned(),
        "kiểm tra Fastboot" => "check Fastboot".to_owned(),
        "đọc thông tin Fastboot" => "read Fastboot information".to_owned(),
        "kiểm tra root" => "check root access".to_owned(),
        "quét thiết bị MTP" => "scan for MTP devices".to_owned(),
        "kết nối MTP và đọc bộ nhớ" => "connect to MTP and read storage".to_owned(),
        "quét cổng Download Mode Samsung" => "scan Samsung Download Mode ports".to_owned(),
        "đọc Download Mode (mã thiết bị và PIT)" => "read Download Mode PIT".to_owned(),
        "đọc thư mục MTP" => "read MTP folder".to_owned(),
        "gửi tệp qua MTP" => "upload file via MTP".to_owned(),
        "tải tệp MTP về máy tính" => "download MTP file to computer".to_owned(),
        "cập nhật animation" => "update animation scales".to_owned(),
        "khởi động mềm Android" => "soft reboot Android".to_owned(),
        _ => label.to_owned(),
    }
}

fn with_mtp_runtime<T, F>(future: F) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|error| format!("Không thể khởi tạo tác vụ MTP: {error}"))?;
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(120), future)
            .await
            .map_err(|_| "Thao tác MTP quá thời gian chờ (120 giây).".to_owned())?
    })
}

async fn resolve_mtp_parent(
    storage: &Storage,
    path: &[String],
) -> Result<Option<ObjectHandle>, String> {
    let mut parent = None;
    for folder_name in path {
        let objects = storage
            .list_objects(parent.clone())
            .await
            .map_err(|error| error.to_string())?;
        let folder = objects
            .into_iter()
            .find(|object| object.is_folder() && object.filename == *folder_name)
            .ok_or_else(|| format!("Không tìm thấy thư mục “{folder_name}”."))?;
        parent = Some(folder.handle);
    }
    Ok(parent)
}

async fn list_mtp_entries(
    storage: &Storage,
    parent: Option<ObjectHandle>,
) -> Result<Vec<MtpEntry>, String> {
    let mut entries: Vec<_> = storage
        .list_objects(parent)
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|object| {
            let is_folder = object.is_folder();
            MtpEntry {
                name: object.filename,
                is_folder,
                size: object.size,
            }
        })
        .collect();
    entries.sort_by(|left, right| {
        right
            .is_folder
            .cmp(&left.is_folder)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    Ok(entries)
}

fn parse_system_monitor(output: &str) -> Result<SystemMonitor, String> {
    let property = |name: &str| {
        output
            .lines()
            .find_map(|line| {
                let (key, value) = line.trim().split_once('=')?;
                (key == name).then(|| value.trim().to_owned())
            })
            .unwrap_or_default()
    };
    let memory_kb = |name: &str| {
        output.lines().find_map(|line| {
            let (key, value) = line.trim().split_once(':')?;
            (key == name)
                .then(|| value.split_whitespace().next()?.parse::<u64>().ok())
                .flatten()
        })
    };
    let ram_total = memory_kb("MemTotal")
        .ok_or_else(|| "Không đọc được tổng RAM từ /proc/meminfo.".to_owned())?;
    let ram_available = memory_kb("MemAvailable")
        .or_else(|| memory_kb("MemFree"))
        .ok_or_else(|| "Không đọc được RAM còn khả dụng từ /proc/meminfo.".to_owned())?;
    let storage = output.lines().find_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.last() != Some(&"/data") || fields.len() < 6 {
            return None;
        }
        Some((
            fields[1].parse::<u64>().ok()?,
            fields[3].parse::<u64>().ok()?,
        ))
    });
    let (storage_total, storage_available) = storage.unwrap_or_default();
    let battery_value = |name: &str| {
        output.lines().find_map(|line| {
            let (key, value) = line.trim().split_once(':')?;
            (key == name).then(|| value.trim().to_owned())
        })
    };
    let battery_level = battery_value("level")
        .map(|value| format!("{value}%"))
        .unwrap_or_else(|| "—".to_owned());
    let battery_temperature = battery_value("temperature")
        .and_then(|value| value.parse::<i32>().ok())
        .map(|value| format!("{:.1} °C", value as f32 / 10.0))
        .unwrap_or_else(|| "—".to_owned());
    let battery_status = battery_value("status").unwrap_or_default();

    Ok(SystemMonitor {
        serial: String::new(),
        manufacturer: property("manufacturer"),
        model: property("model"),
        device: property("device"),
        soc: property("soc"),
        board: property("board"),
        android: property("android"),
        security_patch: property("security_patch"),
        abi: property("abi"),
        kernel: property("kernel"),
        cpu_cores: property("cpu_cores"),
        cpu_percent: cpu_usage_percent(&property("cpu_start"), &property("cpu_end")),
        ram_total,
        ram_available,
        storage_total,
        storage_available,
        battery_level,
        battery_temperature,
        battery_status,
    })
}

fn cpu_usage_percent(start: &str, end: &str) -> Option<f32> {
    fn counters(line: &str) -> Option<(u64, u64)> {
        let values: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        if values.len() < 4 {
            return None;
        }
        let total = values.iter().take(8).copied().sum();
        let idle = values[3].saturating_add(values.get(4).copied().unwrap_or_default());
        Some((total, idle))
    }

    let (start_total, start_idle) = counters(start)?;
    let (end_total, end_idle) = counters(end)?;
    let total_delta = end_total.saturating_sub(start_total);
    if total_delta == 0 {
        return None;
    }
    let idle_delta = end_idle.saturating_sub(start_idle);
    Some(
        (total_delta.saturating_sub(idle_delta) as f32 / total_delta as f32 * 100.0)
            .clamp(0.0, 100.0),
    )
}

fn battery_status_label(status: &str, language: Language) -> &'static str {
    match status {
        "2" => language.text("Đang sạc", "Charging"),
        "3" => language.text("Đang xả", "Discharging"),
        "4" => language.text("Không sạc", "Not charging"),
        "5" => language.text("Đầy", "Full"),
        "1" | "" => language.text("Không rõ", "Unknown"),
        _ => language.text("Khác", "Other"),
    }
}

fn monitor_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.label(label);
    ui.label(if value.is_empty() { "—" } else { value });
    ui.end_row();
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

fn resolve_tool(name: &str) -> Result<PathBuf, String> {
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        let local_app_data = PathBuf::from(local_app_data);
        let candidate = local_app_data
            .join("MyAndroidKit")
            .join("platform-tools")
            .join(format!("{name}.exe"));
        if candidate.is_file() {
            return Ok(candidate);
        }

        let legacy_candidate = local_app_data
            .join("DroidDesk")
            .join("platform-tools")
            .join(format!("{name}.exe"));
        if legacy_candidate.is_file() {
            return Ok(legacy_candidate);
        }
    }

    if let Ok(executable) = env::current_exe() {
        let mut directory = executable.parent();
        for _ in 0..4 {
            let Some(current) = directory else {
                break;
            };
            let candidate = current.join("platform-tools").join(format!("{name}.exe"));
            if candidate.is_file() {
                return Ok(candidate);
            }
            directory = current.parent();
        }
    }

    let exe_name = format!("{name}.exe");
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            for candidate_name in [&exe_name, name] {
                let candidate = directory.join(candidate_name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }

    Err(format!(
        "Không tìm thấy {name}.exe. Mở tab Thiết bị và chọn “Tải và cài ADB + Fastboot”, hoặc cài Android Platform Tools thủ công."
    ))
}

fn scrcpy_install_dir() -> Result<PathBuf, String> {
    let local_app_data = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "Không xác định được thư mục LOCALAPPDATA của Windows.".to_owned())?;
    Ok(local_app_data.join("MyAndroidKit").join("scrcpy"))
}

fn resolve_scrcpy() -> Result<PathBuf, String> {
    let candidate = scrcpy_install_dir()?.join("scrcpy.exe");
    if candidate.is_file() {
        Ok(candidate)
    } else {
        Err("Chưa cài scrcpy đầy đủ.".to_owned())
    }
}

fn install_scrcpy() -> Result<PathBuf, String> {
    let install_dir = scrcpy_install_dir()?;
    fs::create_dir_all(&install_dir)
        .map_err(|error| format!("Không thể tạo thư mục scrcpy: {error}"))?;
    let mut archive = ZipArchive::new(Cursor::new(SCRCPY_BUNDLE))
        .map_err(|_| "Gói scrcpy nhúng trong ứng dụng không hợp lệ.".to_owned())?;
    let mut found = false;
    let mut total_uncompressed_size = 0u64;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|error| format!("Không đọc được file trong gói scrcpy: {error}"))?;
        if entry.is_dir() {
            continue;
        }
        let Some(file_name) = entry
            .enclosed_name()
            .and_then(|path| path.file_name().map(|name| name.to_owned()))
        else {
            continue;
        };
        total_uncompressed_size = total_uncompressed_size.saturating_add(entry.size());
        if total_uncompressed_size > MAX_EMBEDDED_SCRCPY {
            return Err("Nội dung scrcpy giải nén quá lớn.".to_owned());
        }
        let mut contents = Vec::new();
        entry
            .take(MAX_EMBEDDED_SCRCPY + 1)
            .read_to_end(&mut contents)
            .map_err(|error| format!("Không giải nén được scrcpy: {error}"))?;
        let destination = install_dir.join(file_name);
        fs::write(&destination, &contents)
            .map_err(|error| format!("Không thể ghi {}: {error}", destination.display()))?;
        if destination.file_name().is_some_and(|name| name == "scrcpy.exe") {
            found = true;
        }
    }
    if !found {
        return Err("Gói scrcpy không chứa scrcpy.exe.".to_owned());
    }
    resolve_scrcpy()
}

fn install_platform_tools() -> Result<PathBuf, String> {
    let archive_bytes = download_platform_tools_archive()?;

    let local_app_data = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "Không xác định được thư mục LOCALAPPDATA của Windows.".to_owned())?;
    let install_dir = local_app_data.join("MyAndroidKit").join("platform-tools");
    extract_platform_tools(&archive_bytes, &install_dir)?;
    Ok(install_dir)
}

fn download_platform_tools_archive() -> Result<Vec<u8>, String> {
    let response = ureq::get(PLATFORM_TOOLS_URL)
        .set("User-Agent", "MyAndroidKit")
        .timeout(Duration::from_secs(120))
        .call()
        .map_err(|error| format!("Không tải được Android Platform Tools từ Google: {error}"))?;
    let mut archive_bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_PLATFORM_TOOLS_DOWNLOAD + 1)
        .read_to_end(&mut archive_bytes)
        .map_err(|error| format!("Không đọc được file Platform Tools tải về: {error}"))?;
    if archive_bytes.len() as u64 > MAX_PLATFORM_TOOLS_DOWNLOAD {
        return Err("Gói Platform Tools tải về vượt quá giới hạn kích thước.".to_owned());
    }
    Ok(archive_bytes)
}

fn extract_platform_tools(
    archive_bytes: &[u8],
    install_dir: &std::path::Path,
) -> Result<(), String> {
    let mut archive = ZipArchive::new(Cursor::new(archive_bytes))
        .map_err(|error| format!("File Platform Tools tải về không phải ZIP hợp lệ: {error}"))?;
    let mut staged_files = Vec::with_capacity(PLATFORM_TOOLS_FILES.len());
    let mut total_uncompressed_size: u64 = 0;
    for file_name in PLATFORM_TOOLS_FILES {
        let entry_name = format!("platform-tools/{file_name}");
        let entry = archive
            .by_name(&entry_name)
            .map_err(|error| format!("Thiếu {file_name} trong gói Platform Tools: {error}"))?;
        total_uncompressed_size = total_uncompressed_size.saturating_add(entry.size());
        if total_uncompressed_size > MAX_PLATFORM_TOOLS_DOWNLOAD {
            return Err(format!("Tệp {file_name} trong gói Platform Tools quá lớn."));
        }
        let mut contents = Vec::new();
        entry
            .take(MAX_PLATFORM_TOOLS_DOWNLOAD + 1)
            .read_to_end(&mut contents)
            .map_err(|error| {
                format!("Không giải nén được {file_name} từ Platform Tools: {error}")
            })?;
        if contents.is_empty() {
            return Err(format!("Tệp {file_name} trong Platform Tools bị rỗng."));
        }
        staged_files.push(((*file_name).to_owned(), contents));
    }
    drop(archive);

    fs::create_dir_all(install_dir).map_err(|error| {
        format!(
            "Không thể tạo thư mục cài Platform Tools {}: {error}",
            install_dir.display()
        )
    })?;
    for (file_name, contents) in staged_files {
        let destination = install_dir.join(&file_name);
        let temporary = install_dir.join(format!("{file_name}.download-{}", std::process::id()));
        let mut file = fs::File::create(&temporary).map_err(|error| {
            format!("Không thể tạo tệp cài đặt {}: {error}", temporary.display())
        })?;
        file.write_all(&contents).map_err(|error| {
            format!("Không thể ghi tệp cài đặt {}: {error}", temporary.display())
        })?;
        drop(file);
        if destination.exists() {
            fs::remove_file(&destination).map_err(|error| {
                format!("Không thể thay thế {}: {error}", destination.display())
            })?;
        }
        fs::rename(&temporary, &destination)
            .map_err(|error| format!("Không thể cài {}: {error}", destination.display()))?;
    }

    Ok(())
}

fn run_tool(
    tool: &str,
    args: &[String],
    serial: Option<&str>,
    check: bool,
) -> Result<Output, String> {
    let executable = resolve_tool(tool)?;
    let mut command = Command::new(executable);
    if let Some(serial) = serial {
        command.arg("-s").arg(serial);
    }
    command.args(args);
    configure_hidden_console(&mut command);
    let output = command
        .output()
        .map_err(|error| format!("Không thể chạy {tool}: {error}"))?;
    if check && !output.status.success() {
        let details = output_text(&output);
        return Err(if details.is_empty() {
            format!("{tool} kết thúc với mã {}.", output.status)
        } else {
            details
        });
    }
    Ok(output)
}

#[cfg(windows)]
fn configure_hidden_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x08000000);
}

#[cfg(not(windows))]
fn configure_hidden_console(_command: &mut Command) {}

fn output_text(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if stdout.is_empty() {
        String::from_utf8_lossy(&output.stderr).trim().to_owned()
    } else {
        stdout
    }
}

fn success_message(output: Output, fallback: &str) -> String {
    let text = output_text(&output);
    if text.is_empty() {
        fallback.to_owned()
    } else {
        text
    }
}

fn adb_sideload_args(path: &std::path::Path) -> Vec<String> {
    vec!["sideload".into(), path.to_string_lossy().into_owned()]
}

fn fastboot_serial() -> Result<String, String> {
    let output = run_tool("fastboot", &["devices".into(), "-l".into()], None, true)?;
    output_text(&output)
        .lines()
        .find_map(|line| line.split_whitespace().next())
        .map(str::trim)
        .filter(|serial| !serial.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "Không tìm thấy thiết bị Fastboot.".to_owned())
}

fn fastboot_reboot_args(serial: &str) -> Vec<String> {
    vec!["-s".into(), serial.into(), "reboot".into()]
}

fn fastboot_reboot_target_args(serial: &str, target: &str) -> Vec<String> {
    vec!["-s".into(), serial.into(), "reboot".into(), target.into()]
}

fn fastboot_set_active_slot_args(serial: &str, slot: &str) -> Vec<String> {
    vec![
        "-s".into(),
        serial.into(),
        "set_active".into(),
        slot.into(),
    ]
}

fn fastboot_erase_args(serial: &str, partition: &str) -> Vec<String> {
    vec![
        "-s".into(),
        serial.into(),
        "erase".into(),
        partition.into(),
    ]
}

fn fastboot_flash_args(serial: &str, partition: &str, path: &std::path::Path) -> Vec<String> {
    vec![
        "-s".into(),
        serial.into(),
        "flash".into(),
        partition.into(),
        path.to_string_lossy().into_owned(),
    ]
}

fn android_keyevent_args(keycode: i32) -> Vec<String> {
    vec![
        "shell".into(),
        "input".into(),
        "keyevent".into(),
        keycode.to_string(),
    ]
}

fn parse_devices(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let serial = fields.next()?;
            let state = fields.next()?;
            Some((serial.to_owned(), state.to_owned()))
        })
        .collect()
}

fn parse_packages(output: &str) -> Vec<String> {
    let mut packages: Vec<String> = output
        .lines()
        .filter_map(|line| line.strip_prefix("package:"))
        .map(str::trim)
        .filter(|package| !package.is_empty())
        .map(str::to_owned)
        .collect();
    packages.sort();
    packages
}

fn uninstall_user_zero_args(package: &str) -> Vec<String> {
    vec![
        "shell".into(),
        "pm".into(),
        "uninstall".into(),
        "--user".into(),
        "0".into(),
        package.into(),
    ]
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([900.0, 650.0])
            .with_min_inner_size([760.0, 540.0]),
        ..Default::default()
    };
    eframe::run_native(
        "MyAndroidKit",
        options,
        Box::new(|creation_context| {
            configure_ui_fonts(&creation_context.egui_ctx)?;
            Ok(Box::new(DroidDeskApp::new()))
        }),
    )
}

fn configure_ui_fonts(
    context: &egui::Context,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(windows)]
    {
        let windows_dir = env::var_os("WINDIR").ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "WINDIR is not set")
        })?;
        let font_path = PathBuf::from(windows_dir).join("Fonts").join("segoeui.ttf");
        let font_bytes = fs::read(&font_path).map_err(|error| {
            std::io::Error::new(
                error.kind(),
                format!(
                    "Không thể tải font Segoe UI hỗ trợ tiếng Việt tại {}: {error}",
                    font_path.display()
                ),
            )
        })?;

        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "segoe_ui".to_owned(),
            egui::FontData::from_owned(font_bytes).into(),
        );
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe_ui".to_owned());
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .insert(0, "segoe_ui".to_owned());
        context.set_fonts(fonts);
    }

    #[cfg(not(windows))]
    let _ = context;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        android_keyevent_args, cpu_usage_percent, download_platform_tools_archive,
        extract_platform_tools, format_bytes, parse_devices, parse_packages,
        parse_system_monitor, adb_sideload_args, fastboot_erase_args, fastboot_flash_args,
        fastboot_set_active_slot_args, translated_task_label, uninstall_user_zero_args,
        Language, RebootMode, PLATFORM_TOOLS_FILES,
    };
    use std::fs;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn make_platform_tools_archive(files: &[&str]) -> Vec<u8> {
        let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
        for file in files {
            archive
                .start_file(
                    format!("platform-tools/{file}"),
                    SimpleFileOptions::default(),
                )
                .unwrap();
            archive.write_all(file.as_bytes()).unwrap();
        }
        archive.finish().unwrap().into_inner()
    }

    fn unique_test_directory() -> std::path::PathBuf {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "myandroidkit-platform-tools-test-{}-{timestamp}",
            std::process::id()
        ))
    }

    #[test]
    fn parses_adb_states_and_serials() {
        let result = parse_devices(
            "List of devices attached\nR58M123 device product:demo\nemulator-5554 unauthorized\n",
        );
        assert_eq!(
            result,
            vec![
                ("R58M123".to_owned(), "device".to_owned()),
                ("emulator-5554".to_owned(), "unauthorized".to_owned())
            ]
        );
    }

    #[test]
    fn builds_native_android_keyevent_arguments() {
        assert_eq!(
            android_keyevent_args(4),
            vec!["shell", "input", "keyevent", "4"]
        );
        assert_eq!(
            android_keyevent_args(187),
            vec!["shell", "input", "keyevent", "187"]
        );
    }

    #[test]
    fn builds_adb_sideload_arguments() {
        assert_eq!(
            adb_sideload_args(std::path::Path::new("update.zip")),
            vec!["sideload", "update.zip"]
        );
    }

    #[test]
    fn builds_read_modify_fastboot_arguments() {
        assert_eq!(
            fastboot_set_active_slot_args("SERIAL", "b"),
            vec!["-s", "SERIAL", "set_active", "b"]
        );
        assert_eq!(
            fastboot_erase_args("SERIAL", "userdata"),
            vec!["-s", "SERIAL", "erase", "userdata"]
        );
        assert_eq!(
            fastboot_flash_args("SERIAL", "boot", std::path::Path::new("boot.img")),
            vec!["-s", "SERIAL", "flash", "boot", "boot.img"]
        );
    }

    #[test]
    fn parses_and_sorts_package_names() {
        let result = parse_packages("package:z.example\npackage:a.example\nignored\n");
        assert_eq!(result, vec!["a.example".to_owned(), "z.example".to_owned()]);
    }

    #[test]
    fn uninstalls_package_only_for_user_zero() {
        assert_eq!(
            uninstall_user_zero_args("com.example.app"),
            vec!["shell", "pm", "uninstall", "--user", "0", "com.example.app"]
        );
    }

    #[test]
    fn formats_bytes_without_losing_small_values() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
    }

    #[test]
    fn parses_system_monitor_resources_and_cpu_usage() {
        let output = concat!(
            "manufacturer=Samsung\n",
            "model=SM-Test\n",
            "soc=Example SoC\n",
            "cpu_cores=8\n",
            "cpu_start=cpu 100 0 50 850 0 0 0 0\n",
            "cpu_end=cpu 150 0 100 950 0 0 0 0\n",
            "MemTotal:        2048000 kB\n",
            "MemAvailable:    1024000 kB\n",
            "Filesystem     1K-blocks    Used Available Use% Mounted on\n",
            "/dev/block/data     1000     500       400  56% /data\n",
            "  level: 85\n",
            "  temperature: 325\n",
            "  status: 2\n",
        );

        let monitor = parse_system_monitor(output).unwrap();

        assert_eq!(monitor.manufacturer, "Samsung");
        assert_eq!(monitor.model, "SM-Test");
        assert_eq!(monitor.ram_total, 2_048_000);
        assert_eq!(monitor.ram_available, 1_024_000);
        assert_eq!(monitor.storage_total, 1_000);
        assert_eq!(monitor.storage_available, 400);
        assert_eq!(monitor.battery_level, "85%");
        assert_eq!(monitor.battery_temperature, "32.5 °C");
        assert_eq!(monitor.battery_status, "2");
        assert_eq!(monitor.cpu_percent, Some(50.0));
        assert_eq!(
            cpu_usage_percent("cpu 10 0 10 80", "cpu 20 0 20 160"),
            Some(20.0)
        );
    }

    #[test]
    fn installs_required_platform_tools_files_from_archive() {
        let archive = make_platform_tools_archive(PLATFORM_TOOLS_FILES);
        let directory = unique_test_directory();

        extract_platform_tools(&archive, &directory).unwrap();

        for file in PLATFORM_TOOLS_FILES {
            assert_eq!(fs::read(directory.join(file)).unwrap(), file.as_bytes());
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn rejects_platform_tools_archive_missing_required_files() {
        let archive = make_platform_tools_archive(&PLATFORM_TOOLS_FILES[..3]);
        let directory = unique_test_directory();

        let error = extract_platform_tools(&archive, &directory).unwrap_err();

        assert!(error.contains("AdbWinUsbApi.dll"));
        assert!(!directory.exists());
    }

    #[test]
    fn maps_reboot_modes_to_adb_arguments() {
        assert_eq!(RebootMode::Normal.adb_argument(), None);
        assert_eq!(RebootMode::Download.adb_argument(), Some("download"));
        assert_eq!(RebootMode::Bootloader.adb_argument(), Some("bootloader"));
        assert_eq!(RebootMode::Fastbootd.adb_argument(), Some("fastboot"));
        assert_eq!(RebootMode::Recovery.adb_argument(), Some("recovery"));
        assert_eq!(RebootMode::Edl.adb_argument(), Some("edl"));
    }

    #[test]
    fn translates_task_labels_for_selected_language() {
        assert_eq!(
            translated_task_label(Language::English, "quét thiết bị ADB"),
            "scan ADB devices"
        );
        assert_eq!(
            translated_task_label(Language::Vietnamese, "quét thiết bị ADB"),
            "quét thiết bị ADB"
        );
        assert_eq!(
            translated_task_label(Language::English, "khôi phục com.example"),
            "restore com.example"
        );
        assert_eq!(
            translated_task_label(Language::English, "gỡ cài đặt com.example cho user 0"),
            "uninstall com.example for user 0"
        );
    }

    #[test]
    #[ignore = "downloads the official Google Android Platform Tools"]
    fn downloads_and_runs_official_adb() {
        let archive = download_platform_tools_archive().unwrap();
        let directory = unique_test_directory();
        extract_platform_tools(&archive, &directory).unwrap();

        let output = std::process::Command::new(directory.join("adb.exe"))
            .arg("version")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("Android Debug Bridge"));

        fs::remove_dir_all(directory).unwrap();
    }
}

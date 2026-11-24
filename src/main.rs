#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod download_mode;

use download_mode::{DownloadModeReport, DownloadPort};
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
use std::time::Duration;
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct Device {
    serial: String,
    state: String,
    model: String,
    android: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Devices,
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
    SetAnimations { serial: String, value: &'static str },
    Reboot { serial: String, mode: RebootMode },
    SoftReboot { serial: String },
    ExitDownloadMode { port_name: String },
}

enum TaskOutput {
    Devices(Vec<Device>),
    Packages(Vec<String>),
    Action(String),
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
    adb_available: bool,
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
            adb_available: resolve_tool("adb").is_ok(),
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
                        Ok(TaskOutput::Action(output)) => {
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

    fn install_platform_tools(&mut self) {
        self.start_task("tải và cài Android Platform Tools từ Google", || {
            let path = install_platform_tools()?;
            Ok(TaskOutput::PlatformTools(path.display().to_string()))
        });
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
                        && device.state == "device"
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
                "Mặc định chỉ liệt kê ứng dụng người dùng. Vô hiệu hóa ứng dụng hệ thống có thể làm hỏng tính năng; chỉ thực hiện khi bạn biết rõ package đó.",
                "Only user apps are listed by default. Disabling system apps can break features; do so only if you know what the package does.",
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
            PendingAction::ExitDownloadMode { .. } => (
                language.text("Thoát Download Mode?", "Exit Download Mode?"),
                language.text(
                    "Điện thoại sẽ được yêu cầu khởi động lại bình thường. Thao tác này không flash hoặc ghi dữ liệu.",
                    "The phone will be asked to reboot normally. This does not flash or write data.",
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
            ui.horizontal(|ui| {
                for (tab, label) in [
                    (Tab::Devices, language.text("Thiết bị", "Devices")),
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
            match self.tab {
                Tab::Devices => self.show_devices(ui),
                Tab::Debloat => self.show_debloat(ui),
                Tab::Files => self.show_files(ui),
                Tab::Diagnostics => self.show_diagnostics(ui),
                Tab::Tweaks => self.show_tweaks(ui),
                Tab::Mtp => self.show_mtp(ui),
                Tab::Advanced => self.show_advanced(ui),
            }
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

    for (vietnamese, english) in [("vô hiệu hóa ", "disable "), ("khôi phục ", "restore ")] {
        if let Some(value) = label.strip_prefix(vietnamese) {
            return format!("{english}{value}");
        }
    }

    match label {
        "quét thiết bị ADB" => "scan ADB devices".to_owned(),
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
        download_platform_tools_archive, extract_platform_tools, format_bytes, parse_devices,
        parse_packages, translated_task_label, Language, RebootMode, PLATFORM_TOOLS_FILES,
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
    fn parses_and_sorts_package_names() {
        let result = parse_packages("package:z.example\npackage:a.example\nignored\n");
        assert_eq!(result, vec!["a.example".to_owned(), "z.example".to_owned()]);
    }

    #[test]
    fn formats_bytes_without_losing_small_values() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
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

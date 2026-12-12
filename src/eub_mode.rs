use std::fs;
use std::path::PathBuf;
use std::time::Duration;

const SAMSUNG_VENDOR_ID: u16 = 0x04e8;
const EXYNOS_EUB_PRODUCT_ID: u16 = 0x1234;

#[derive(Clone, Debug)]
pub struct EubDevice {
    pub device_address: u8,
    pub vid: u16,
    pub pid: u16,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct EubStage {
    pub name: String,
    pub load_addr: u32,
    pub file_path: PathBuf,
}

pub fn list_eub_devices() -> Result<Vec<EubDevice>, String> {
    let devices =
        nusb::list_devices().map_err(|e| format!("Không thể liệt kê thiết bị USB: {e}"))?;

    let mut found = Vec::new();
    for dev in devices {
        if dev.vendor_id() == SAMSUNG_VENDOR_ID && dev.product_id() == EXYNOS_EUB_PRODUCT_ID {
            let product = dev.product_string().unwrap_or("Exynos BootROM (EUB)");
            let label = format!(
                "Addr {:03} — {} ({:04X}:{:04X})",
                dev.device_address(),
                product,
                dev.vendor_id(),
                dev.product_id()
            );
            found.push(EubDevice {
                device_address: dev.device_address(),
                vid: dev.vendor_id(),
                pid: dev.product_id(),
                label,
            });
        }
    }
    Ok(found)
}

pub fn build_dnw_frame(load_addr: u32, payload: &[u8]) -> Vec<u8> {
    let total_size = (8 + payload.len() + 2) as u32;
    let checksum: u16 = payload
        .iter()
        .fold(0u16, |acc, &byte| acc.wrapping_add(byte as u16));

    let mut frame = Vec::with_capacity(total_size as usize);
    frame.extend_from_slice(&load_addr.to_le_bytes());
    frame.extend_from_slice(&total_size.to_le_bytes());
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&checksum.to_le_bytes());
    frame
}

pub async fn send_eub_stages(stages: Vec<EubStage>) -> Result<String, String> {
    if stages.is_empty() {
        return Err("Chưa có tệp giai đoạn nào được chọn.".to_owned());
    }

    let mut log = Vec::new();
    for stage in stages {
        let raw_data = fs::read(&stage.file_path).map_err(|e| {
            format!(
                "Không đọc được tệp {} ({}): {e}",
                stage.name,
                stage.file_path.display()
            )
        })?;

        let frame = build_dnw_frame(stage.load_addr, &raw_data);
        let written = write_bulk_to_eub(frame).await?;
        log.push(format!(
            "Đã gửi {} ({} byte, addr 0x{:08X})",
            stage.name, written, stage.load_addr
        ));

        tokio::time::sleep(Duration::from_millis(800)).await;
    }

    Ok(log.join("\n"))
}

async fn write_bulk_to_eub(packet: Vec<u8>) -> Result<usize, String> {
    let dev_info = nusb::list_devices()
        .map_err(|e| format!("Lỗi quét USB: {e}"))?
        .find(|d| d.vendor_id() == SAMSUNG_VENDOR_ID && d.product_id() == EXYNOS_EUB_PRODUCT_ID)
        .ok_or_else(|| {
            "Không tìm thấy thiết bị EUB (04E8:1234). Hãy kiểm tra cáp và driver WinUSB (Zadig)."
                .to_owned()
        })?;

    let device = dev_info
        .open()
        .map_err(|e| format!("Không mở được thiết bị USB (hãy kiểm tra driver WinUSB): {e}"))?;

    let config = device
        .active_configuration()
        .map_err(|e| format!("Không đọc được cấu hình USB: {e}"))?;

    for interface in config.interfaces() {
        let iface_num = interface.interface_number();
        for alt in interface.alt_settings() {
            for ep in alt.endpoints() {
                if ep.direction() == nusb::transfer::Direction::Out
                    && ep.transfer_type() == nusb::transfer::EndpointType::Bulk
                {
                    let claimed = device.claim_interface(iface_num).map_err(|e| {
                        format!("Không chiếm được quyền interface {iface_num}: {e}")
                    })?;

                    let total_len = packet.len();
                    let completion = claimed.bulk_out(ep.address(), packet).await;
                    completion
                        .status
                        .map_err(|e| format!("Lỗi truyền dữ liệu Bulk OUT: {e}"))?;

                    return Ok(total_len);
                }
            }
        }
    }

    Err("Thiết bị không có endpoint Bulk OUT hợp lệ.".to_owned())
}

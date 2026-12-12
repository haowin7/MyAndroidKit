# MyAndroidKit

English | [Tiếng Việt](./README.vi.md)

MyAndroidKit is a small Windows desktop utility for managing an Android device you own or are authorized to administer. The app is written in Rust and uses a native desktop UI; Python is not required to run the compiled application.

The interface can be switched between Vietnamese and English. MyAndroidKit is released under the MIT License; see [LICENSE](./LICENSE).

Download the latest Windows executable from the [GitHub Releases page](https://github.com/haowin7/MyAndroidKit/releases/latest).

## Requirements

- Windows 10 or later
- Rust and Cargo to build from source
- Windows Segoe UI font (`C:\Windows\Fonts\segoeui.ttf`) for Vietnamese UI text
- A USB cable and USB debugging enabled for ADB features
- Internet access the first time you install Platform Tools

Users do not need to install ADB separately. On the **Devices** tab, choose **Download and install ADB + Fastboot**. MyAndroidKit downloads the official Windows Platform Tools ZIP directly from Google over HTTPS, verifies the required files are present, and installs them under `%LOCALAPPDATA%\MyAndroidKit\platform-tools`. This is a one-time setup. ADB/Fastboot are not bundled or redistributed with MyAndroidKit. MTP file browsing does not require ADB.

## Build and run

Install Rust for Windows and the Visual C++ Build Tools, then double-click `build.bat` or run:

```powershell
cargo build --release
```

`build.bat` creates `MyAndroidKit.exe` in the project folder (and the Cargo build remains under `target\release`). Run `MyAndroidKit.exe` directly; no launcher `.bat` is needed. The release executable is a GUI app and does not open a console window. End users do not need Python, Rust, or a separately installed ADB to run MyAndroidKit.

The app loads Segoe UI from Windows at startup so Vietnamese diacritics render correctly without bundling or installing a separate font. `build.bat` is only a developer convenience for compiling the Rust source.

Connect the phone, enable **Developer options > USB debugging**, then accept the RSA authorization prompt on the phone. Select a row with status `device` before using ADB actions. If the device is not detected, install the appropriate USB driver and press **Refresh devices**.

## Included features

- ADB device discovery and Android-management actions; ADB is not used by the MTP or Download Mode readers
- Read-only CPU, RAM, /data storage, battery, and device details (SoC, Android version, security patch, kernel) over ADB; refreshes every 1 second while open
- Full scrcpy v5.1 is embedded directly in MyAndroidKit.exe; it is unpacked on startup and provides H.264, mouse, and keyboard control without downloading scrcpy separately
- Native in-app controls cover Back, Home, Overview, Power, and volume while full scrcpy remains responsible for complex video and mouse/keyboard interaction
- One-click download and installation of official Google Android Platform Tools
- Reboot to Android, Download mode, bootloader, FastbootD, Recovery, or EDL; soft-restart the Android framework
- App listing (user apps by default); disable/restore packages and explicitly uninstall packages for Android user 0
- APK installation and file push/pull
- Run ADB sideload for ZIP packages from Recovery using Apply from ADB, with confirmation before sending
- Save the latest 500 logcat lines and take a device screenshot
- Set Android animation scales to 0.5x or restore them to 1x
- MTP device information (manufacturer, model, MTP version, serial, USB IDs), storage capacity, folder browsing, and file download/upload
- Read-only Samsung Download Mode session over a Samsung USB COM port, including the PIT partition map
- A confirmed, non-flashing normal reboot to exit Samsung Download Mode
- Switchable Vietnamese and English interface
- Fastboot device detection and a read-only root check
- Background execution for ADB, MTP, and Download Mode operations so the UI remains responsive

## Safety and limitations

- Debloat supports `pm disable-user --user 0` and `pm enable --user 0` for reversible disable/restore actions. It also provides confirmed `pm uninstall --user 0 <package>`; uninstall may delete app data and removed app APKs may require reinstalling. Disabling or uninstalling system packages can break device features; leave **Show system apps** off unless you know what a package does.
- The app does not unlock bootloaders or execute arbitrary root commands. Fastboot partition writes and erase actions are read from explicit user choices and require confirmation; incompatible files or partitions can erase data or make a device unbootable.
- Reboot modes are device/vendor dependent. Download, bootloader, FastbootD, Recovery, and EDL require confirmation; EDL may be unsupported and may require manufacturer service tools to exit.
- Soft reboot restarts Android's zygote/framework and can close running apps; the device may deny it unless the required privileges are available.
- Fastboot support currently only detects connected bootloader devices. It does not expose flash or unlock actions.
- The Advanced tab can read Fastboot details such as serial, product/model, bootloader, secure/unlocked status, active slot, and `getvar all`; read-only with no flashing or unlocking.
- The Advanced tab also supports Fastboot reboot, active-slot switching, partition erase, and flashing a selected `.img/.bin` file. Every write action requires confirmation because it can erase data or make the device unbootable.
- MTP browsing and file transfer use Windows' device support. Unlock the phone and select **File transfer / Android Auto** in its USB notification; Samsung devices may ask for a separate data-access confirmation. Explorer remains available as an alternative.
- MTP reads only fields the device publishes through MTP, plus storage/file metadata; the MTP version is not necessarily the Android OS version.
- The Download Mode reader requires the Samsung USB driver to expose the Odin/VCOM COM port. It performs the `ODIN`/`LOKE` handshake, reads the PIT table, then closes the session without requesting a reboot. The separate **Exit Download Mode** action asks for confirmation, ends the session, and requests a normal reboot without flashing or writing partitions. If no Samsung COM port appears, the app does not change drivers; install the official Samsung USB driver and scan again.
- Download Mode/PIT does not provide Android version or security patch. The displayed CPU bootloader ID and PIT storage type are raw reported identifiers and are not treated as a definitive chipset or UFS model.
- Android versions and vendors may restrict settings, package management, screenshots, and log output. The app displays command errors rather than assuming success.
- Logs and screenshots can contain private information. Review them before sharing.

## Credits

- [Google Android Platform Tools](https://developer.android.com/tools/releases/platform-tools) provides the official `adb` and `fastboot` binaries downloaded and used by MyAndroidKit.
- [scrcpy](https://github.com/Genymobile/scrcpy) provides the embedded screen-mirroring engine and Android-side server. Scrcpy is developed by Genymobile and its contributors under its source license.
- [egui](https://github.com/emilk/egui) and [eframe](https://github.com/emilk/egui) provide the desktop UI framework.
- [mtp-rs](https://github.com/mtp-rs/mtp-rs) provides MTP device and file access.
- [nusb](https://github.com/kevinmehall/nusb) provides USB device discovery and access used by the Exynos/EUB module.
- [rfd](https://github.com/PolyMeilex/rfd), [Tokio](https://tokio.rs/), [ureq](https://github.com/algesten/ureq), [zip](https://github.com/zip-rs/zip2), [bytes](https://github.com/tokio-rs/bytes), and [image](https://github.com/image-rs/image) provide supporting desktop, network, archive, and image functionality.

## Development checks

```powershell
cargo test
cargo build --release
```

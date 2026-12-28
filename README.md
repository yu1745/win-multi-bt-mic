<p align="center"><img src="assets/mic.png" width="82" alt="Wireless Mic"></p>

# win-multi-bt-mic

让 Windows 系统蓝牙继续连接原有设备，同时让第二只 USB 蓝牙适配器独立接收一支蓝牙麦克风。适合希望在同一台电脑上使用多支蓝牙麦克风、又无法在 Windows 设置里为每支麦克风指定适配器的场景。

![Wireless Mic 麦克风设置界面，显示 DJI Mic Mini 的连接状态、音质和输入电平](assets/microphone.png)

**当前支持一个系统蓝牙通道和一个专用接收通道。** 系统侧的设备仍由 Windows 管理。本程序一次接管一个专用适配器，输出一个独立的虚拟录音端点。若要同时录制两路，请在支持多输入的录音软件中分别添加系统麦克风和虚拟麦克风。程序不负责混音或跨设备时钟同步。尚未完成不同品牌麦克风的双路同时录制验证。

## 工作原理

- 系统适配器保持 Windows 蓝牙驱动。额外的适配器通过 libusb-win32 交给 Rust 用户态蓝牙接收进程。
- 普通蓝牙通话设备通过 HFP 协商 mSBC（16 kHz）或 CVSD（8 kHz）。只支持播放的蓝牙设备不能作为麦克风使用。
- 初代 DJI Mic Mini 的自动模式优先尝试标准串口上的 OsmoAudio V1，实测可接收 48 kHz 单声道 LC3。连续两次启动失败会尝试 HFP。已测试固件 02.03.17.00 和 CSR 0A12:0001 适配器。
- 程序将音频写入 CABLE Input，应用从 VB-CABLE 录音端读取。端点名称默认跟随麦克风，可在“虚拟麦克风”页关闭。输出采样率不会提升低带宽输入的原始音质。

## 准备环境

1. 使用 Windows 11 x64，安装 [Windows App Runtime](https://learn.microsoft.com/windows/apps/windows-app-sdk/downloads) 和 [VB-CABLE](https://vb-audio.com/Cable/)。当前 windows-reactor 版本面向 Windows App Runtime 2.6.4。将 CABLE Input 设为双声道 48 kHz。
2. 准备一只额外的 USB 蓝牙适配器。确认设备实例路径，再在“USB 适配器”页选择专用设备。**不要切换主蓝牙适配器的驱动**，否则键鼠和其他蓝牙连接可能中断。内置保护名单只覆盖部分型号。
3. 内置切换功能需要管理员确认，只能使用 Windows 驱动存储中已有的兼容驱动包。首次使用若缺少驱动，请先为专用设备安装 [libusb-win32](https://github.com/mcuee/libusb-win32) 和相应的 libusb0.dll。Windows 通用 WinUSB 驱动与 libusb0 不通用。

## 构建和启动

安装 Rust stable MSVC、Visual Studio C++ 生成工具和 Windows SDK。仓库不包含第三方驱动、厂商应用或运行时。

```powershell
cargo build --release --locked
cargo test --release --locked
.\target\release\mic-panel.exe
```

长期使用时，请先将唯一的可执行文件 `mic-panel.exe` 复制到固定目录，从那里启动，再开启自启。直接从 target 启用自启后清理编译目录会导致启动路径失效。

1. 让麦克风进入配对模式，在“蓝牙设备”中搜索并连接。若已经被其他程序独占，请先断开旧连接。
2. 在录音软件中选择带有 VB-Audio Virtual Cable 标识的录音端点。“关于”页可查看丢帧、缓冲欠载和接收状态。
3. 关闭面板后托盘继续运行。单击托盘图标打开设置，右键可静音、启停接收、切换登录自启或完全退出。登录自启只针对当前用户，会在后台连接上次选中的设备。
4. 如需卸载，先取消登录自启和名称跟随，停止接收，按需恢复专用适配器的 Windows 蓝牙驱动，再从托盘退出。驱动和虚拟声卡由用户独立管理。

## 隐私与反馈

配对密钥、设备地址、偏好和诊断日志保存在当前用户的 %LOCALAPPDATA%\WirelessMic 下。配对密钥为本地明文，请保护该目录。报告问题时只提供系统版本、适配器型号、编码和必要的脱敏日志，不要上传密钥、原始抓包或录音。在 PowerShell 中运行 `.\mic-panel.exe --probe --check-output | Out-Host` 可检查虚拟麦克风是否有非零电平，不保存录音。

## 许可与致谢

独立社区项目，与 DJI、Microsoft 和 VB-Audio 无隶属关系。项目代码采用 [MIT](LICENSE) 许可，第三方依赖和驱动各自遵循其原许可证。BLE 状态字段参考 [dji-mic-mo](https://github.com/usokawa/dji-mic-mo)。界面使用 windows-reactor，音频使用 CPAL、lc3 和 bt-classic-sbc。

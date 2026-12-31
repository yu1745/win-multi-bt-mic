#![windows_subsystem = "windows"]
mod probe;
mod radio;
mod tray;
use std::time::Duration;
use windows_reactor::*;

const MINT: Color = Color::rgb(0, 131, 146);
const INK: Color = Color::rgb(27, 27, 28);
const SUB: Color = Color::rgb(92, 94, 98);
const TILE: Color = Color::argb(159, 255, 255, 255);

use config::Paths;
use mic_panel::{config, engine, ipc::*, routing, usb};
use std::time::Instant;
fn text(s: impl AsRef<str>, size: f64, c: Color) -> TextBlock {
    TextBlock::new()
        .text(s)
        .foreground(c)
        .font_size(size)
        .vertical_alignment(VerticalAlignment::Center)
}
fn bold(s: impl AsRef<str>, size: f64) -> TextBlock {
    text(s, size, INK).font_weight(FontWeight::SEMI_BOLD)
}
fn row(a: impl Into<View>, b: impl Into<View>) -> Grid {
    Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .column_spacing(14.)
        .children((
            Border::new()
                .vertical_alignment(VerticalAlignment::Center)
                .content(a),
            Border::new()
                .vertical_alignment(VerticalAlignment::Center)
                .grid_column(1)
                .content(b),
        ))
}
fn h() -> StackPanel {
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(12.)
}
fn v(g: f64) -> StackPanel {
    StackPanel::new().spacing(g)
}
fn tile() -> Border {
    Border::new()
        .background(TILE)
        .border_brush(Color::argb(18, 0, 0, 0))
        .border_thickness(1.)
        .corner_radius(5.)
        .padding(Thickness::new(18., 13., 18., 13.))
}
fn icon(g: &str) -> TextBlock {
    text(g, 21., MINT).font_family("Segoe Fluent Icons")
}
#[derive(Clone)]
enum Msg {
    OpenLog,
    Page(usize),
    Search(String),
    Back,
    Tick,
    Mute(bool),
    Gain(f64),
    Select(String),
    Power,
    Scan,
    Refresh,
    Quality(Option<usize>),
    Driver(String),
    Follow(bool),
    Startup(bool),
}
struct Panel {
    page: usize,
    history: Vec<(usize, String)>,
    query: String,
    timer: Option<ComponentTimer>,
    paths: Paths,
    devices: Vec<(String, String)>,
    radios: Vec<usb::Radio>,
    address: String,
    endpoint: String,
    follow: bool,
    quality: usize,
    capabilities: String,
    last: Instant,
    error: String,
    status: String,
    state: u32,
    gain: f64,
    mute: bool,
    peaks: [f32; 84],
    rate: u32,
    frames: u32,
    lost: u32,
    dropped: u32,
    reception: [u32; 6],
}
impl Panel {
    fn tick(&mut self, force: bool) {
        let old = self.state;
        self.state = 0;
        let mut peak = 0.;
        if let Ok(s) = Shared::open(false) {
            self.state = s.get(STATE);
            self.rate = s.get(RATE);
            self.frames = s.get(FRAMES);
            self.lost = s.get(LOST);
            self.dropped = s.get(DROPPED);
            self.reception = std::array::from_fn(|i| s.get(9 + i));
            self.gain = s.get(GAIN) as f64 - 12.;
            self.mute = s.get(MUTE) != 0;
            peak = f32::from_bits(s.get(PEAK)).clamp(0., 1.);
        }
        self.peaks.rotate_left(1);
        self.peaks[83] = if self.state == 2 && !self.mute {
            peak
        } else {
            0.
        };
        if force || old != self.state || self.last.elapsed().as_secs() >= 3 {
            self.devices = self.paths.devices();
            self.address = self.paths.selected();
            self.quality = mic_panel::quality::preference(&self.paths);
            self.capabilities = mic_panel::quality::describe(&self.paths);
            self.endpoint = engine::endpoint()
                .map(|(_, n)| n)
                .unwrap_or_else(|_| "未找到 VB-CABLE".into());
            self.radios = usb::enumerate().unwrap_or_default();
            self.last = Instant::now();
            self.status = match self.state {
                1 => "正在连接".into(),
                2 => if self.mute {
                    "●  已静音"
                } else {
                    "●  已连接"
                }
                .into(),
                3 => "正在搜索蓝牙设备".into(),
                4 => std::fs::read_to_string(self.paths.at("error.txt"))
                    .unwrap_or_else(|_| "正在重试".into()),
                5 => "正在释放接收器".into(),
                _ => "接收已停止".into(),
            };
        }
    }
    fn schedule(&mut self, c: &ComponentContext<Self>) {
        self.timer = Some(c.set_timeout(
            Duration::from_millis(
                if self.state == 2 && self.page == 0 && self.query.is_empty() {
                    85
                } else {
                    600
                },
            ),
            Msg::Tick,
        ));
    }
    fn act(&mut self, m: Msg) -> config::Result<()> {
        let state = Shared::open(false).ok();
        match m {
            Msg::Quality(Some(i)) if i != self.quality => {
                mic_panel::quality::change(&self.paths, i)?;
                self.quality = i;
                if let Some(s) = state {
                    s.set(COMMAND, RECONNECT);
                }
            }
            Msg::Gain(v) => {
                if let Some(s) = state {
                    s.set(GAIN, (v.round() + 12.) as u32);
                    self.gain = v
                }
            }
            Msg::Mute(b) => {
                if let Some(s) = state {
                    s.set(MUTE, b as u32);
                    self.mute = b;
                    self.last = Instant::now() - Duration::from_secs(5)
                }
            }
            Msg::Power => {
                if let Some(s) = state {
                    s.set(COMMAND, STOP)
                } else {
                    engine::start()?
                }
            }
            Msg::Scan => {
                if let Some(s) = state {
                    s.set(COMMAND, SCAN)
                } else {
                    engine::start_scan()?
                }
            }
            Msg::Select(a) => {
                if !config::valid_address(&a) {
                    return Err("无效蓝牙地址".into());
                }
                config::save(
                    &self.paths.at("selected.json"),
                    serde_json::json!({"address":a}),
                )?;
                if let Some(s) = state {
                    s.set(COMMAND, RECONNECT)
                } else {
                    engine::start()?
                }
                self.page = 0;
                self.tick(true);
            }
            Msg::Follow(b) => {
                if b != self.follow {
                    routing::sync(&self.paths, b)?;
                    self.follow = b;
                    self.tick(true);
                }
            }
            Msg::Startup(b) => tray::startup(b)?,
            Msg::Driver(id) => mic_panel::driver::launch(&id)?,
            Msg::OpenLog => {
                let path = self.paths.at("hfp.log");
                if !path.exists() {
                    return Err("还没有接收日志，请先启动接收或搜索设备".into());
                }
                std::process::Command::new("notepad.exe")
                    .arg(path)
                    .spawn()?;
            }
            Msg::Refresh => self.tick(true),
            _ => {}
        }
        Ok(())
    }
}
impl Component for Panel {
    type Input = Paths;
    type Message = Msg;
    fn create(p: &Paths, c: &ComponentContext<Self>) -> Self {
        let mut panel = Self {
            page: if std::env::args().any(|a| a == "--usb") {
                2
            } else {
                0
            },
            history: vec![],
            query: String::new(),
            timer: None,
            paths: p.clone(),
            devices: vec![],
            radios: vec![],
            address: String::new(),
            endpoint: String::new(),
            follow: routing::follows(p),
            quality: 0,
            capabilities: String::new(),
            last: Instant::now(),
            error: String::new(),
            status: String::new(),
            state: 0,
            gain: 0.,
            mute: false,
            peaks: [0.; 84],
            rate: 0,
            frames: 0,
            lost: 0,
            dropped: 0,
            reception: [0; 6],
        };
        panel.tick(true);
        panel.schedule(c);
        panel
    }
    fn update(&mut self, m: Msg, c: &ComponentContext<Self>) {
        match m {
            Msg::Page(i) => {
                if self.page != i || !self.query.is_empty() {
                    self.history.push((self.page, self.query.clone()));
                    self.page = i
                }
                self.query.clear();
                self.tick(true)
            }
            Msg::Back => {
                if !self.query.is_empty() {
                    self.query.clear()
                } else if let Some((i, query)) = self.history.pop() {
                    self.page = i;
                    self.query = query;
                    self.tick(true);
                }
            }
            Msg::Search(q) => self.query = q,
            Msg::Tick => {
                tray::set_panel_icon();
                self.tick(false)
            }
            _ => self.error = self.act(m).err().map(|e| e.to_string()).unwrap_or_default(),
        }
        self.schedule(c)
    }
    fn view(&self, _: &Paths, c: &mut ViewContext<Self>) -> View {
        let name = self
            .devices
            .iter()
            .find(|(a, _)| a == &self.address)
            .map(|d| d.1.as_str())
            .unwrap_or("尚未选择设备");
        let status = &self.status;
        let active = self.state == 2 && !self.mute;
        let level = 20. * self.peaks[83].max(0.00001).log10();
        let source = match (self.state, self.rate) {
            (2, 48000) => "LC3  ·  48 kHz  ·  单声道",
            (2, 16000) => "mSBC  ·  16 kHz  ·  单声道",
            (2, 8000) => "CVSD  ·  8 kHz  ·  单声道",
            _ => "等待蓝牙音频",
        };
        const NAV: [(&str, &str, Color, &str); 5] = [
            (
                "麦克风",
                "\u{e720}",
                Color::rgb(0, 142, 146),
                "声音 输入 增益 静音 音量 电平 音质 编码 CVSD mSBC LC3 OsmoAudio",
            ),
            (
                "蓝牙设备",
                "\u{e702}",
                Color::rgb(0, 111, 225),
                "配对 连接 搜索",
            ),
            (
                "USB 适配器",
                "\u{e88e}",
                Color::rgb(89, 96, 177),
                "驱动 CSR libusb 0A12",
            ),
            (
                "虚拟麦克风",
                "\u{e995}",
                Color::rgb(0, 127, 194),
                "输出 设备名称 VB-CABLE 跟随",
            ),
            (
                "关于",
                "\u{e946}",
                Color::rgb(100, 109, 124),
                "版本 诊断 Wireless Mic",
            ),
        ];
        let query = self.query.trim().to_lowercase();
        let search = !query.is_empty();
        let nav: Vec<View> = NAV
            .iter()
            .enumerate()
            .map(|(i, (label, g, color, _))| {
                let selected = !search && self.page == i;
                Button::new()
                    .style(ButtonStyle::Subtle)
                    .height(38.)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .horizontal_content_alignment(HorizontalAlignment::Left)
                    .padding(0.)
                    .background(if selected {
                        Color::argb(13, 0, 0, 0)
                    } else {
                        Color::transparent()
                    })
                    .automation_name(NAV[i].0)
                    .on_click(c.message(Msg::Page(i)))
                    .content(
                        h().children((
                            Border::new()
                                .width(3.)
                                .height(17.)
                                .corner_radius(2.)
                                .background(if selected { MINT } else { Color::transparent() }),
                            icon(g).foreground(*color).font_size(19.),
                            text(label, 14., INK),
                        )),
                    )
                    .into()
            })
            .collect();
        let side = v(24.).margin(Thickness::new(14., 16., 12., 0.)).children((
            h().margin(Thickness::new(8., 0., 0., 0.)).children((
                Image::new()
                    .source_data(EncodedImage::from_static(include_bytes!(
                        "../assets/mic.png"
                    )))
                    .width(48.)
                    .height(48.),
                v(2.)
                    .vertical_alignment(VerticalAlignment::Center)
                    .children((
                        bold("Wireless Mic", 15.),
                        text(
                            if self.state == 2 {
                                "接收中"
                            } else {
                                "设备管理"
                            },
                            12.,
                            SUB,
                        ),
                    )),
            )),
            v(3.).children(nav),
        ));
        let title = TitleBar::new()
            .icon(Icon::image_data(EncodedImage::from_static(include_bytes!(
                "../assets/mic.png"
            ))))
            .title("麦克风设置")
            .is_back_button_visible(true)
            .is_back_button_enabled(search || !self.history.is_empty())
            .on_back_requested(c.message(Msg::Back))
            .content(
                Grid::new()
                    .width(460.)
                    .margin(Thickness::new(14., 6., 14., 6.))
                    .children((
                        TextBox::new()
                            .placeholder_text("查找设置")
                            .corner_radius(17.)
                            .background(TILE)
                            .padding(Thickness::new(35., 5., 12., 5.))
                            .text(self.query.as_str())
                            .on_text_changed(
                                c.callback(|s: std::rc::Rc<str>| Msg::Search(s.to_string())),
                            ),
                        icon("\u{e721}")
                            .font_size(14.)
                            .foreground(SUB)
                            .margin(Thickness::new(13., 0., 0., 0.))
                            .horizontal_alignment(HorizontalAlignment::Left)
                            .is_hit_test_visible(false),
                    )),
            );
        const HOME: usize = NAV.len();
        let heading: View = if self.page == HOME && !search {
            bold("设置", 28.).into()
        } else {
            h().spacing(12.)
                .children((
                    Button::new()
                        .style(ButtonStyle::Subtle)
                        .padding(Thickness::new(4., 1., 4., 3.))
                        .margin(Thickness::new(-4., 0., 0., 0.))
                        .automation_name("设置")
                        .automation_id("SettingsHome")
                        .on_click(c.message(Msg::Page(HOME)))
                        .content(text("设置", 28., SUB)),
                    icon("\u{e76c}").font_size(13.).foreground(SUB),
                    bold(
                        if search {
                            "搜索结果"
                        } else {
                            NAV[self.page].0
                        },
                        28.,
                    ),
                ))
                .into()
        };
        let label = |g: &str, title: &str, desc: &str| {
            h().spacing(16.).children((
                icon(g).font_size(19.).foreground(INK),
                v(2.).children((text(title, 14., INK), text(desc, 12., SUB))),
            ))
        };
        let link = |i: usize, desc: &str| {
            Button::new()
                .horizontal_alignment(HorizontalAlignment::Stretch)
                .horizontal_content_alignment(HorizontalAlignment::Stretch)
                .padding(Thickness::new(18., 13., 18., 13.))
                .background(TILE)
                .automation_name(NAV[i].0)
                .on_click(c.message(Msg::Page(i)))
                .content(row(
                    label(NAV[i].1, NAV[i].0, desc),
                    icon("\u{e76c}").foreground(SUB).font_size(13.),
                ))
        };
        let section = |s: &str| bold(s, 14.).margin(Thickness::new(0., 19., 0., 4.));
        let mut cards: Vec<View> = vec![];
        if !self.error.is_empty() {
            cards.push(text(&self.error, 14., Color::rgb(174, 30, 30)).into());
        }
        if !search && matches!(self.page, 0 | 1 | 4) {
            let failed = self.state == 4;
            cards.push(
                row(
                    text(
                        if failed { status } else { "蓝牙接收日志" },
                        13.,
                        if failed { Color::rgb(174, 30, 30) } else { SUB },
                    ),
                    Button::new()
                        .content("查看日志")
                        .on_click(c.message(Msg::OpenLog)),
                )
                .into(),
            );
        }
        let power = || {
            Button::new()
                .content(if self.state == 0 {
                    "启动接收"
                } else {
                    "停止接收"
                })
                .on_click(c.message(Msg::Power))
        };
        if search {
            for (i, (title, _, _, terms)) in NAV.iter().enumerate() {
                if format!("{title} {terms}").to_lowercase().contains(&query) {
                    cards.push(link(i, terms).into());
                }
            }
            if cards.is_empty() {
                cards.push(text("没有找到匹配的设置，请尝试其他关键词。", 14., SUB).into());
            }
        } else {
            match self.page {
                HOME => {
                    cards.push(link(0, &format!("{name}  ·  {status}")).into());
                    cards.push(link(1, "搜索、选择和连接蓝牙麦克风").into());
                    cards.push(link(2, "查看 USB 接收器和管理设备驱动").into());
                    cards.push(link(3, &format!("{}  ·  设置名称同步", self.endpoint)).into());
                    cards.push(link(4, "版本信息和音频接收统计").into());
                }
                0 => {
                    cards.push(
                        tile()
                            .content(row(
                                h().spacing(16.).children((
                                    Border::new()
                                        .width(46.)
                                        .height(46.)
                                        .corner_radius(23.)
                                        .background(Color::rgb(217, 240, 240))
                                        .content(
                                            icon("\u{e720}")
                                                .horizontal_alignment(HorizontalAlignment::Center),
                                        ),
                                    v(2.).children((
                                        bold(name, 17.),
                                        text(
                                            if self.state == 4 {
                                                "正在重试"
                                            } else {
                                                status
                                            },
                                            12.,
                                            if active { Color::rgb(15, 117, 67) } else { SUB },
                                        ),
                                    )),
                                )),
                                h().children((
                                    power(),
                                    Button::new()
                                        .content("切换设备")
                                        .on_click(c.message(Msg::Page(1))),
                                )),
                            ))
                            .into(),
                    );
                    cards.push(section("输入设置").into());
                    cards.push(
                        tile()
                            .content(
                                row(
                                    label("\u{e8d6}", "蓝牙音质", &self.capabilities),
                                    ComboBox::new()
                                        .automation_name("蓝牙音质")
                                        .width(188.)
                                        .items_source(
                                            mic_panel::quality::OPTIONS
                                                [..if mic_panel::quality::is_mini(
                                                    &self.devices,
                                                    &self.address,
                                                ) {
                                                    4
                                                } else {
                                                    3
                                                }]
                                                .to_vec(),
                                        )
                                        .selected_index(self.quality)
                                        .on_selection_changed(c.callback(Msg::Quality)),
                                ),
                            )
                            .into(),
                    );
                    let bars: Vec<View> = (0..84)
                        .map(|i| {
                            let y = self.peaks[i as usize];
                            Border::new()
                                .grid_column(i)
                                .vertical_alignment(VerticalAlignment::Center)
                                .height(3. + 53. * f64::from(y.sqrt()))
                                .corner_radius(2.)
                                .background(if active { MINT } else { SUB })
                                .into()
                        })
                        .collect();
                    let wave = Grid::new()
                        .height(58.)
                        .columns([GridLength::STAR; 84])
                        .column_spacing(3.)
                        .children(bars);
                    cards.push(
                        tile()
                            .content(
                                v(8.).children((
                                    row(
                                        label("\u{e9d9}", "输入电平", source),
                                        text(
                                            if active && level > -99. {
                                                format!("{level:.1} dBFS")
                                            } else {
                                                "−∞ dBFS".into()
                                            },
                                            14.,
                                            MINT,
                                        )
                                        .font_family("Consolas"),
                                    ),
                                    wave,
                                )),
                            )
                            .into(),
                    );
                    cards.push(
                        tile()
                            .content(row(
                                h().spacing(16.).children((
                                    icon("\u{e767}").foreground(INK).font_size(19.),
                                    text("输入增益", 14., INK),
                                )),
                                h().children((
                                    text(format!("{:+.0} dB", self.gain), 14., INK).width(49.),
                                    Slider::new()
                                        .width(235.)
                                        .minimum(-12.)
                                        .maximum(12.)
                                        .step_frequency(1.)
                                        .value(self.gain)
                                        .on_value_changed(c.callback(Msg::Gain)),
                                )),
                            ))
                            .into(),
                    );
                    cards.push(
                        tile()
                            .content(row(
                                h().spacing(16.).children((
                                    icon("\u{e74f}").foreground(INK).font_size(19.),
                                    text("静音", 14., INK),
                                )),
                                ToggleSwitch::new()
                                    .is_on(self.mute)
                                    .on_content("开")
                                    .off_content("关")
                                    .on_toggled(c.callback(Msg::Mute)),
                            ))
                            .into(),
                    );
                    cards.push(section("相关设置").into());
                    cards.push(link(3, &self.endpoint).into());
                    cards.push(
                        link(
                            2,
                            usb::receiver(&self.radios)
                                .map(|r| r.service.as_str())
                                .unwrap_or_else(|e| e),
                        )
                        .into(),
                    );
                }
                1 => {
                    cards.push(
                        row(
                            text("搜索时会暂时中断音频，结束后自动重连。", 13., SUB),
                            Button::new()
                                .content(if self.state == 3 {
                                    "搜索中…"
                                } else {
                                    "搜索附近设备"
                                })
                                .on_click(c.message(Msg::Scan)),
                        )
                        .into(),
                    );
                    cards.push(section("已知设备").into());
                    for (a, n) in &self.devices {
                        let used = *a == self.address && self.state == 2;
                        cards.push(
                            tile()
                                .content(row(
                                    label("\u{e702}", n, a),
                                    if used {
                                        power()
                                    } else {
                                        Button::new()
                                            .content("连接")
                                            .on_click(c.message(Msg::Select(a.clone())))
                                    },
                                ))
                                .into(),
                        );
                    }
                }
                2 => {
                    cards.push(
                        row(
                            text("检测已接入的 USB 蓝牙控制器", 14., SUB),
                            Button::new()
                                .content("刷新")
                                .on_click(c.message(Msg::Refresh)),
                        )
                        .into(),
                    );
                    for r in &self.radios {
                        let tag = if r.problem != 0 {
                            format!("错误 {}", r.problem)
                        } else if r.service.eq_ignore_ascii_case("libusb0") {
                            "专用接收器".into()
                        } else {
                            "系统设备".into()
                        };
                        cards.push(
                            tile()
                                .content(v(6.).children((
                                    row(
                                        label(
                                            "\u{e88e}",
                                            &r.name,
                                            &format!("{}  ·  {}", r.service, r.inf),
                                        ),
                                        text(tag, 13., MINT),
                                    ),
                                    text(&r.id, 12., SUB),
                                    if mic_panel::driver::eligible(r) {
                                        Button::new()
                                            .content(if r.service.eq_ignore_ascii_case("libusb0") {
                                                "恢复 Windows 蓝牙驱动"
                                            } else {
                                                "设为专用接收器"
                                            })
                                            .on_click(c.message(Msg::Driver(r.id.clone())))
                                            .into()
                                    } else {
                                        View::from(text("系统蓝牙 · 已保护", 12., SUB))
                                    },
                                )))
                                .into(),
                        );
                    }
                    if let Err(e) = usb::receiver(&self.radios) {
                        cards.push(text(e, 14., SUB).into());
                    }
                }
                3 => {
                    cards.push(
                        tile()
                            .content(label(
                                "\u{e995}",
                                &self.endpoint,
                                "VB-Audio Virtual Cable  ·  WASAPI",
                            ))
                            .into(),
                    );
                    cards.push(
                        tile()
                            .content(row(
                                text("跟随蓝牙设备名称", 14., INK),
                                ToggleSwitch::new()
                                    .is_on(self.follow)
                                    .on_content("开")
                                    .off_content("关")
                                    .on_toggled(c.callback(Msg::Follow)),
                            ))
                            .into(),
                    );
                    cards.push(section("音频路径").into());
                    cards.push(
                        tile()
                            .content(row(
                                label("\u{e720}", name, source),
                                text("CABLE Input  ·  48 kHz", 14., SUB),
                            ))
                            .into(),
                    );
                    cards.push(link(1, "选择蓝牙麦克风").into());
                }
                _ => {
                    cards.push(
                        tile()
                            .content(label(
                                "\u{e946}",
                                "Wireless Mic  ·  0.1.0",
                                "Rust  ·  WinUI Reactor  ·  WASAPI",
                            ))
                            .into(),
                    );
                    cards.push(
                        tile()
                            .content(row(
                                label(
                                    "\u{e823}",
                                    "登录时自动启动",
                                    "在托盘后台连接上次使用的麦克风",
                                ),
                                ToggleSwitch::new()
                                    .is_on(tray::enabled())
                                    .on_content("开")
                                    .off_content("关")
                                    .on_toggled(c.callback(Msg::Startup)),
                            ))
                            .into(),
                    );
                    cards.push(section("本次接收").into());
                    if self.state == 2 {
                        let [packets, bad, decoded, filled, gaps, resync] = self.reception;
                        for (label, count, total) in [
                            (
                                if self.rate == 48000 {
                                    "LC3 异常帧"
                                } else {
                                    "蓝牙异常包"
                                },
                                bad,
                                packets,
                            ),
                            ("已补偿音频帧", filled, decoded.saturating_add(filled)),
                        ] {
                            if total > 0 {
                                let value = format!(
                                    "{count} / {total}  ·  {:.1}%",
                                    100.0 * count as f64 / total as f64
                                );
                                cards.push(
                                    tile()
                                        .content(row(text(label, 14., INK), bold(value, 14.)))
                                        .into(),
                                );
                            }
                        }
                        if self.rate == 16000 {
                            cards.push(
                                tile()
                                    .content(row(
                                        text("mSBC 缺帧 / 重新同步", 14., INK),
                                        bold(format!("{gaps} / {resync}"), 14.),
                                    ))
                                    .into(),
                            );
                        }
                    }
                    for (k, n) in [
                        ("音频帧", self.frames),
                        ("缓冲欠载次数", self.lost),
                        ("丢弃采样数", self.dropped),
                    ] {
                        cards.push(
                            tile()
                                .content(row(text(k, 14., INK), bold(n.to_string(), 14.)))
                                .into(),
                        )
                    }
                    cards.push(
                        text(
                            "关闭控制面板后仍会继续接收。可在麦克风页停止接收。",
                            13.,
                            SUB,
                        )
                        .into(),
                    );
                }
            }
        }
        let body = v(19.)
            .margin(Thickness::new(20., 15., 26., 28.))
            .max_width(1050.)
            .children((heading, v(4.).children(cards)));
        c.window_title("Wireless Mic · 麦克风设置");
        c.window_visuals(
            WindowVisuals::new()
                .theme(WindowTheme::Light)
                .backdrop(SystemBackdrop::Mica),
        );
        Grid::new()
            .rows([GridLength::Auto, GridLength::STAR])
            .children((
                title,
                Grid::new()
                    .grid_row(1)
                    .columns([GridLength::Pixel(255.), GridLength::STAR])
                    .children((side, ScrollViewer::new().grid_column(1).content(body))),
            ))
            .into()
    }
}
fn main() -> config::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--radio") => return radio::run(&Paths::load()?),
        Some("--probe") => {
            use windows::Win32::System::Console::*;
            unsafe {
                if GetStdHandle(STD_OUTPUT_HANDLE).is_err() {
                    let _ = AttachConsole(ATTACH_PARENT_PROCESS);
                }
            }
            return probe::run();
        }
        _ => {}
    }
    std::panic::set_hook(Box::new(|i| {
        if let Ok(p) = Paths::load() {
            let _ = std::fs::write(p.at("ui-error.txt"), i.to_string());
        }
    }));
    let args: Vec<_> = std::env::args().collect();
    if args.len() == 4 && args[1] == "--driver" {
        mic_panel::driver::elevated(&args[2], &args[3]);
        return Ok(());
    }
    let paths = Paths::load()?;
    if std::env::args().any(|a| a == "--engine") {
        return engine::run(&paths);
    }
    if !args.iter().any(|a| a == "--panel") {
        return tray::run(&paths, args.iter().any(|a| a == "--startup"));
    }
    let error_file = paths.at("window-error.txt");
    App::run_component_with_policy::<Panel>(
        paths,
        WindowPolicy::new()
            .title("Wireless Mic")
            .theme(WindowTheme::Light)
            .client_size(1010., 745.)
            .minimum_client_size(840., 510.),
    )
    .inspect_err(|e| {
        let _ = std::fs::write(error_file, e.to_string());
    })?;
    Ok(())
}

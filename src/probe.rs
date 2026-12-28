use mic_panel::{config, engine, ipc, routing, usb};
pub fn run() -> config::Result<()> {
    let p = config::Paths::load()?;
    if std::env::args().any(|a| a == "--check-output") {
        return verify_output();
    }
    if std::env::args().any(|a| a == "--restore") {
        routing::sync(&p, false)?
    }
    if std::env::args().any(|a| a == "--follow") {
        routing::sync(&p, true)?
    }
    println!("{:?} {:?}", engine::endpoint(), usb::enumerate());
    println!("{} devices", p.devices().len());
    if let Ok(s) = ipc::Shared::open(false) {
        if std::env::args().any(|a| a == "--stop") {
            s.set(ipc::COMMAND, ipc::STOP);
        }
        println!(
            "state {} frames {} rate {} peak {} under {} dropped {}",
            s.get(0),
            s.get(6),
            s.get(2),
            f32::from_bits(s.get(1)),
            s.get(5),
            s.get(7)
        );
    }
    if std::env::args().any(|a| a == "--engine") {
        engine::run(&p)?;
    }
    Ok(())
}

fn verify_output() -> config::Result<()> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use std::sync::{
        Arc,
        atomic::{AtomicU32, Ordering::Relaxed},
    };
    let (id, name) = engine::endpoint()?;
    let expected = format!("{name} (VB-Audio Virtual Cable)");
    let host = cpal::default_host();
    let mut devices = host
        .input_devices()?
        .filter(|d| d.name().is_ok_and(|s| s == expected));
    let device = devices.next().ok_or("找不到对应的 VB-CABLE 端点")?;
    if devices.next().is_some() {
        return Err("存在多个同名录音端点".into());
    }
    let config = device.default_input_config()?;
    println!(
        "{} {:?}, default={}",
        id,
        config,
        host.default_input_device()
            .and_then(|d| d.name().ok())
            .as_deref()
            == Some(&expected)
    );
    let level = Arc::new(AtomicU32::new(0));
    let l = level.clone();
    let input = device.build_input_stream(
        &config.into(),
        move |samples: &[f32], _| {
            let peak = samples.iter().fold(0f32, |peak, x| peak.max(x.abs()));
            l.fetch_max(peak.to_bits(), Relaxed);
        },
        |e| eprintln!("{e}"),
        None,
    )?;
    input.play()?;
    let mut received = false;
    for _ in 0..8 {
        std::thread::sleep(std::time::Duration::from_millis(400));
        let peak = f32::from_bits(level.swap(0, Relaxed));
        received |= peak > 0.;
        println!("{expected}: {peak:.6}");
    }
    if !received {
        return Err("未检测到非零音频".into());
    }
    Ok(())
}

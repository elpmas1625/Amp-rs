mod audio;
mod dsp;
mod state;

use std::io::{self, BufRead};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use tracing::info;
use tracing_subscriber::EnvFilter;

use crate::audio::asio_host::{
    AsioConfig, AsioHost, DEFAULT_ASIO_DEVICE_HINT, DEFAULT_INPUT_CHANNEL_INDEX, OutputMode,
    list_asio_devices, list_wasapi_output_devices,
};
use crate::state::SharedState;

struct CliArgs {
    list_devices: bool,
    device_hint: Option<String>,
    input_channel: usize,
    output_mode: OutputMode,
    output_device_hint: Option<String>,
}

fn parse_args() -> Result<CliArgs> {
    let mut list_devices = false;
    let mut device_hint = Some(DEFAULT_ASIO_DEVICE_HINT.to_string());
    let mut input_channel = DEFAULT_INPUT_CHANNEL_INDEX;
    let mut output_mode = OutputMode::Asio;
    let mut output_device_hint = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--list-devices" | "-l" => list_devices = true,
            "--device" | "-d" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--device requires a device name argument"))?;
                device_hint = Some(value);
            }
            "--channel" | "-c" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--channel requires a 1-based channel number"))?;
                let ch_1based: usize = value.parse().map_err(|_| {
                    anyhow::anyhow!("Invalid channel number '{value}'; expected a positive integer (e.g. 2 for AG03 Ch2)")
                })?;
                if ch_1based == 0 {
                    anyhow::bail!("Channel number is 1-based (use 1 for Ch1, 2 for Ch2)");
                }
                input_channel = ch_1based - 1;
            }
            "--wasapi-out" | "-w" => {
                output_mode = OutputMode::Wasapi;
            }
            "--output-device" | "-o" => {
                let value = args.next().ok_or_else(|| {
                    anyhow::anyhow!("--output-device requires a WASAPI output device name")
                })?;
                output_mode = OutputMode::Wasapi;
                output_device_hint = Some(value);
            }
            "--help" | "-h" => {
                println!(
                    "amp-rs (Phase 1: ASIO Low-Latency Passthrough)\n\n\
                     USAGE:\n\
                     \x20 amp-rs [OPTIONS]\n\n\
                     OPTIONS:\n\
                     \x20 -l, --list-devices          List available ASIO and WASAPI output devices and exit\n\
                     \x20 -d, --device <NAME>         Substring of ASIO input device name (default: \"{DEFAULT_ASIO_DEVICE_HINT}\")\n\
                     \x20 -c, --channel <NUM>         1-based input channel number (default: 2 for AG03 Ch2)\n\
                     \x20 -w, --wasapi-out            Output via Windows default WASAPI device (e.g. INZONE H9)\n\
                     \x20 -o, --output-device <NAME>  Output via matching WASAPI device (implies --wasapi-out)\n\
                     \x20 -h, --help                  Print this help message"
                );
                std::process::exit(0);
            }
            other => {
                anyhow::bail!("Unknown argument: '{other}'. Run with --help for usage.");
            }
        }
    }

    Ok(CliArgs {
        list_devices,
        device_hint,
        input_channel,
        output_mode,
        output_device_hint,
    })
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = parse_args()?;

    if cli.list_devices {
        let asio_devices = list_asio_devices()?;
        if asio_devices.is_empty() {
            println!("No ASIO devices found.");
        } else {
            println!("Available ASIO devices:");
            for (idx, name) in asio_devices.iter().enumerate() {
                println!("  [{idx}] {name}");
            }
        }

        let wasapi_devices = list_wasapi_output_devices()?;
        println!("\nAvailable WASAPI output devices:");
        for (idx, name) in wasapi_devices.iter().enumerate() {
            println!("  [{idx}] {name}");
        }
        return Ok(());
    }

    let state = Arc::new(SharedState::new());
    let asio_config = AsioConfig {
        device_hint: cli.device_hint,
        input_channel: cli.input_channel,
        output_mode: cli.output_mode,
        output_device_hint: cli.output_device_hint,
    };

    let host = AsioHost::start(&asio_config, Arc::clone(&state))?;

    println!("=== Amp-rs Phase 1: Audio Passthrough Running ===");
    println!(
        "  Input (ASIO)   : {} — Ch{} (index {} / {} total, {} Hz, {:?})",
        host.info.input_device_name,
        host.info.selected_input_channel + 1,
        host.info.selected_input_channel,
        host.info.input_channels,
        host.info.input_sample_rate,
        host.info.input_format
    );
    println!(
        "  Output ({:?}) : {} — {} ch Dual-Mono ({} Hz, {:?})",
        host.info.output_mode,
        host.info.output_device_name,
        host.info.output_channels,
        host.info.output_sample_rate,
        host.info.output_format
    );
    if let Some(frames) = host.info.actual_buffer_frames {
        let one_way_ms = (frames as f64 / host.info.output_sample_rate as f64) * 1000.0;
        println!("  Output Buffer  : {frames} samples (~{one_way_ms:.2} ms)");
    } else {
        println!("  Output Buffer  : {:?}", host.info.buffer_size);
    }
    println!("Press Enter to stop...");

    // Spawn a lightweight monitor thread on the non-audio side to report meters and xruns.
    let monitor_state = Arc::clone(&state);
    let monitor_handle = std::thread::spawn(move || {
        while monitor_state.running.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(1));
            let s = monitor_state.take_meter_snapshot();
            info!(
                in_cb = s.input_callbacks,
                out_cb = s.output_callbacks,
                ch1_peak = format_args!("{:.4}", s.ch1_peak),
                ch2_peak = format_args!("{:.4}", s.ch2_peak),
                out_peak = format_args!("{:.4}", s.output_peak),
                overruns = s.overruns,
                underruns = s.underruns,
                in_err = s.input_errors,
                out_err = s.output_errors,
                "Audio meter"
            );
        }
    });

    // Wait for Enter key to stop cleanly.
    let mut line = String::new();
    let _ = io::stdin().lock().read_line(&mut line);

    state.running.store(false, Ordering::Relaxed);
    drop(host);
    let _ = monitor_handle.join();

    let final_stats = state.take_meter_snapshot();
    info!(
        in_cb = final_stats.input_callbacks,
        out_cb = final_stats.output_callbacks,
        overruns = final_stats.overruns,
        underruns = final_stats.underruns,
        input_errors = final_stats.input_errors,
        output_errors = final_stats.output_errors,
        "ASIO passthrough stopped"
    );

    Ok(())
}

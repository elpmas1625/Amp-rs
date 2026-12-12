#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod dsp;
mod preset;
mod state;
mod ui;

use std::io::{self, BufRead};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Result, anyhow};
use eframe::egui;
use tracing::info;
use tracing_subscriber::EnvFilter;

use crate::audio::asio_host::{
    AsioConfig, AsioHost, DEFAULT_ASIO_DEVICE_HINT, DEFAULT_INPUT_CHANNEL_INDEX, OutputMode,
    list_asio_devices, list_wasapi_output_devices,
};
use crate::dsp::processor::{DEFAULT_IR_PARTITION_SIZE, MAX_PEDAL_SLOTS, ProcessorConfig};
use crate::preset::Preset;
use crate::state::SharedState;
use crate::ui::app::{AmpApp, GuiLaunchConfig};

#[cfg(all(windows, not(debug_assertions)))]
mod win_console {
    use std::ffi::c_void;

    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const STD_ERROR_HANDLE: u32 = (-12i32) as u32;
    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(dwProcessId: u32) -> i32;
        fn AllocConsole() -> i32;
        fn GetConsoleWindow() -> *mut c_void;
        fn GetStdHandle(nStdHandle: u32) -> *mut c_void;
    }

    fn has_valid_std_handle(handle_id: u32) -> bool {
        // SAFETY: Win32 GetStdHandle is safe to call with standard handle constants.
        let handle = unsafe { GetStdHandle(handle_id) };
        !handle.is_null() && handle != INVALID_HANDLE_VALUE
    }

    fn has_console() -> bool {
        // SAFETY: Win32 GetConsoleWindow takes no arguments and returns HWND or NULL.
        unsafe { !GetConsoleWindow().is_null() }
    }

    /// Attach to the parent process's console (if any) when stdout/stderr are not already redirected.
    pub fn attach_parent_console_if_needed() {
        if has_console() {
            return;
        }
        if has_valid_std_handle(STD_OUTPUT_HANDLE) && has_valid_std_handle(STD_ERROR_HANDLE) {
            return;
        }
        // SAFETY: Win32 AttachConsole with ATTACH_PARENT_PROCESS attaches to the parent console if present.
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    /// Ensure an interactive console is available for `--cli` mode.
    /// Returns `true` if a new dedicated console window was allocated by this process.
    pub fn ensure_cli_console() -> bool {
        if has_console() {
            return false;
        }
        if has_valid_std_handle(STD_INPUT_HANDLE) && has_valid_std_handle(STD_OUTPUT_HANDLE) {
            return false;
        }
        // Allocate a dedicated console so `--cli` stdin does not contend with a parent shell
        // that returned its prompt immediately for a GUI-subsystem binary.
        // SAFETY: Win32 AllocConsole creates a new console for the calling process.
        unsafe { AllocConsole() != 0 }
    }
}

#[cfg(not(all(windows, not(debug_assertions))))]
mod win_console {
    pub fn attach_parent_console_if_needed() {}

    pub fn ensure_cli_console() -> bool {
        false
    }
}

struct CliArgs {
    show_help: bool,
    cli_mode: bool,
    list_devices: bool,
    device_hint: Option<String>,
    input_channel: usize,
    output_mode: OutputMode,
    output_device_hint: Option<String>,
    nam_path: Option<PathBuf>,
    ir_path: Option<PathBuf>,
    pedal_paths: [Option<PathBuf>; MAX_PEDAL_SLOTS],
    input_gain_db: f32,
    output_volume_db: f32,
    bypass_amp: bool,
    bypass_ir: bool,
    ir_partition_size: usize,
    ir_normalize: bool,
    preset_path: Option<PathBuf>,
}

fn print_help() {
    println!(
        "amp-rs (Phase 5: Windows GUI Guitar Amp Simulator — Pedals + NAM + IR + FX + Tuner + Presets)\n\n\
         USAGE:\n\
         \x20 amp-rs [OPTIONS]\n\n\
         MODE OPTIONS:\n\
         \x20     --cli                   Run in headless CLI mode instead of launching the GUI\n\
         \x20 -l, --list-devices          List available ASIO and WASAPI output devices and exit\n\n\
         AUDIO I/O OPTIONS:\n\
         \x20 -d, --device <NAME>         Substring of ASIO input device name (default: \"{DEFAULT_ASIO_DEVICE_HINT}\")\n\
         \x20 -c, --channel <NUM>         1-based input channel number (default: 2 for AG03/AG06 Ch2)\n\
         \x20 -w, --wasapi-out            Output via Windows default WASAPI device (e.g. INZONE H9)\n\
         \x20 -o, --output-device <NAME>  Output via matching WASAPI device (implies --wasapi-out)\n\n\
         DSP / MODEL / PRESET OPTIONS:\n\
         \x20 -p, --preset <PATH>         Load a saved .json preset on startup\n\
         \x20     --pedal <PATH>          Load a pre-amp pedal .nam/.namb file (repeatable up to {MAX_PEDAL_SLOTS} times)\n\
         \x20 -n, --nam <PATH>            Path to a .nam or .namb Neural Amp Modeler file\n\
         \x20 -i, --ir <PATH>             Path to a mono .wav speaker cabinet IR file\n\
         \x20 -g, --input-gain <DB>       Input gain in dB (default: 0.0, range: -48..+48)\n\
         \x20 -v, --output-volume <DB>    Output volume in dB (default: 0.0, range: -60..+24)\n\
         \x20     --bypass-amp            Bypass the NAM amp model\n\
         \x20     --bypass-ir             Bypass the cabinet IR convolution\n\
         \x20     --ir-partition <N>      UPOLS IR partition size in samples (default: {DEFAULT_IR_PARTITION_SIZE})\n\
         \x20     --ir-normalize          Peak-normalize loaded IR to 1.0 (default: off)\n\
         \x20 -h, --help                  Print this help message"
    );
}

fn parse_args() -> Result<CliArgs> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from<I, S>(args: I) -> Result<CliArgs>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut show_help = false;
    let mut cli_mode = false;
    let mut list_devices = false;
    let mut device_hint = Some(DEFAULT_ASIO_DEVICE_HINT.to_string());
    let mut input_channel = DEFAULT_INPUT_CHANNEL_INDEX;
    let mut output_mode = OutputMode::Asio;
    let mut output_device_hint = None;
    let mut nam_path = None;
    let mut ir_path = None;
    let mut pedal_paths: [Option<PathBuf>; MAX_PEDAL_SLOTS] = std::array::from_fn(|_| None);
    let mut next_pedal_slot = 0usize;
    let mut input_gain_db: f32 = 0.0;
    let mut output_volume_db: f32 = 0.0;
    let mut bypass_amp = false;
    let mut bypass_ir = false;
    let mut ir_partition_size = DEFAULT_IR_PARTITION_SIZE;
    let mut ir_normalize = false;
    let mut preset_path = None;

    let mut args = args.into_iter().map(Into::into);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--cli" => cli_mode = true,
            "--list-devices" | "-l" => list_devices = true,
            "--device" | "-d" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--device requires a device name argument"))?;
                device_hint = Some(value);
            }
            "--channel" | "-c" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--channel requires a 1-based channel number"))?;
                let ch_1based: usize = value.parse().map_err(|_| {
                    anyhow!(
                        "Invalid channel number '{value}'; expected a positive integer (e.g. 2 for AG03/AG06 Ch2)"
                    )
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
                    anyhow!("--output-device requires a WASAPI output device name")
                })?;
                output_mode = OutputMode::Wasapi;
                output_device_hint = Some(value);
            }
            "--nam" | "-n" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--nam requires a path to a .nam/.namb file"))?;
                nam_path = Some(PathBuf::from(value));
            }
            "--ir" | "-i" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--ir requires a path to a .wav IR file"))?;
                ir_path = Some(PathBuf::from(value));
            }
            "--pedal" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--pedal requires a path to a .nam/.namb pedal file"))?;
                if next_pedal_slot >= MAX_PEDAL_SLOTS {
                    anyhow::bail!(
                        "Too many --pedal arguments (maximum {MAX_PEDAL_SLOTS} slots supported)"
                    );
                }
                pedal_paths[next_pedal_slot] = Some(PathBuf::from(value));
                next_pedal_slot += 1;
            }
            "--input-gain" | "-g" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--input-gain requires a dB value (e.g. 6.0)"))?;
                input_gain_db = value.parse().map_err(|_| {
                    anyhow!("Invalid --input-gain value '{value}'; expected a number in dB")
                })?;
            }
            "--output-volume" | "-v" => {
                let value = args.next().ok_or_else(|| {
                    anyhow!("--output-volume requires a dB value (e.g. -3.0)")
                })?;
                output_volume_db = value.parse().map_err(|_| {
                    anyhow!("Invalid --output-volume value '{value}'; expected a number in dB")
                })?;
            }
            "--bypass-amp" => bypass_amp = true,
            "--bypass-ir" => bypass_ir = true,
            "--ir-partition" => {
                let value = args.next().ok_or_else(|| {
                    anyhow!("--ir-partition requires a sample count (e.g. 64, 128, 256)")
                })?;
                ir_partition_size = value.parse().map_err(|_| {
                    anyhow!("Invalid --ir-partition value '{value}'; expected a positive integer")
                })?;
                if ir_partition_size < 16 {
                    anyhow::bail!("--ir-partition must be at least 16 samples");
                }
            }
            "--ir-normalize" => ir_normalize = true,
            "--preset" | "-p" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--preset requires a path to a .json preset file"))?;
                preset_path = Some(PathBuf::from(value));
            }
            "--help" | "-h" => {
                show_help = true;
                break;
            }
            other => {
                anyhow::bail!("Unknown argument: '{other}'. Run with --help for usage.");
            }
        }
    }

    Ok(CliArgs {
        show_help,
        cli_mode,
        list_devices,
        device_hint,
        input_channel,
        output_mode,
        output_device_hint,
        nam_path,
        ir_path,
        pedal_paths,
        input_gain_db,
        output_volume_db,
        bypass_amp,
        bypass_ir,
        ir_partition_size,
        ir_normalize,
        preset_path,
    })
}

fn run_cli_mode(cli: CliArgs) -> Result<()> {
    let state = Arc::new(SharedState::new());
    state.set_input_gain_db(cli.input_gain_db);
    state.set_output_volume_db(cli.output_volume_db);
    state.set_amp_bypass(cli.bypass_amp);
    state.set_ir_bypass(cli.bypass_ir);

    let asio_config = AsioConfig {
        device_hint: cli.device_hint,
        input_channel: cli.input_channel,
        output_mode: cli.output_mode,
        output_device_hint: cli.output_device_hint,
    };

    let dsp_config = ProcessorConfig {
        pedal_paths: cli.pedal_paths,
        nam_path: cli.nam_path,
        ir_path: cli.ir_path,
        ir_partition_size: cli.ir_partition_size,
        ir_normalize: cli.ir_normalize,
    };

    let host = AsioHost::start(&asio_config, &dsp_config, Arc::clone(&state))?;
    let out_sr = host.info.output_sample_rate;

    println!("=== Amp-rs CLI Mode: NAM + Cabinet IR Engine Running ===");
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
        "  Output ({:?}) : {} — {} ch Front-L/R Stereo ({} Hz, {:?})",
        host.info.output_mode,
        host.info.output_device_name,
        host.info.output_channels,
        out_sr,
        host.info.output_format
    );
    if let Some(frames) = host.info.actual_buffer_frames {
        let one_way_ms = (frames as f64 / out_sr as f64) * 1000.0;
        println!("  Output Buffer  : {frames} samples (~{one_way_ms:.2} ms)");
    } else {
        println!("  Output Buffer  : {:?}", host.info.buffer_size);
    }

    for (idx, maybe_pedal) in host.info.dsp_summary.pedals.iter().enumerate() {
        if let Some(pedal) = maybe_pedal {
            println!(
                "  Pedal {} [ACTIVE]: {} ({}, {} Hz)",
                idx + 1,
                pedal.file_name,
                pedal.architecture,
                pedal.model_sample_rate
            );
        }
    }

    match &host.info.dsp_summary.nam_model {
        Some(nam) => {
            let status = if cli.bypass_amp { "BYPASSED" } else { "ACTIVE" };
            println!(
                "  NAM Amp [{status}]: {} ({}, {} Hz)",
                nam.file_name, nam.architecture, nam.model_sample_rate
            );
        }
        None => println!("  NAM Amp        : None (clean passthrough)"),
    }

    match &host.info.dsp_summary.cab_ir {
        Some(ir) => {
            let status = if cli.bypass_ir { "BYPASSED" } else { "ACTIVE" };
            let ir_lat_ms = (ir.latency_samples as f64 / out_sr as f64) * 1000.0;
            println!(
                "  Cab IR  [{status}]: {} ({} samples @ {} Hz, partition={}, latency={:.2} ms)",
                ir.file_name, ir.ir_samples, ir.sample_rate, ir.partition_size, ir_lat_ms
            );
        }
        None => println!("  Cab IR         : None"),
    }

    println!(
        "  Gain Staging   : Input {:+.1} dB | Output {:+.1} dB",
        state.input_gain_db(),
        state.output_volume_db()
    );
    println!("Press Enter to stop...");

    let monitor_state = Arc::clone(&state);
    let monitor_handle = std::thread::spawn(move || {
        while monitor_state.running.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(1));
            let s = monitor_state.take_meter_snapshot();
            let budget_us = if s.block_frames > 0 && out_sr > 0 {
                (s.block_frames as f64 / out_sr as f64) * 1_000_000.0
            } else {
                0.0
            };
            let cpu_pct = if budget_us > 0.0 {
                (s.dsp_avg_us / budget_us) * 100.0
            } else {
                0.0
            };
            info!(
                in_cb = s.input_callbacks,
                out_cb = s.output_callbacks,
                ch1_peak = format_args!("{:.4}", s.ch1_peak),
                ch2_peak = format_args!("{:.4}", s.ch2_peak),
                out_peak = format_args!("{:.4}", s.output_peak),
                block = s.block_frames,
                dsp_avg_us = format_args!("{:.1}", s.dsp_avg_us),
                dsp_max_us = s.dsp_max_us,
                budget_us = format_args!("{:.0}", budget_us),
                cpu_pct = format_args!("{:.1}%", cpu_pct),
                overruns = s.overruns,
                underruns = s.underruns,
                in_err = s.input_errors,
                out_err = s.output_errors,
                "Audio meter"
            );
        }
    });

    let mut line = String::new();
    let _ = io::stdin().lock().read_line(&mut line);

    state.running.store(false, Ordering::Relaxed);
    drop(host);
    let _ = monitor_handle.join();

    Ok(())
}

fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
}

fn run_list_devices() -> Result<()> {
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
    Ok(())
}

fn run_gui_mode(cli: CliArgs) -> Result<()> {
    let (initial_preset, initial_preset_name) = if let Some(ref path) = cli.preset_path {
        let preset = Preset::load_from_file(path)?;
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        (Some(preset), Some(name))
    } else {
        (None, None)
    };

    let launch = GuiLaunchConfig {
        asio: AsioConfig {
            device_hint: cli.device_hint,
            input_channel: cli.input_channel,
            output_mode: cli.output_mode,
            output_device_hint: cli.output_device_hint,
        },
        dsp: ProcessorConfig {
            pedal_paths: cli.pedal_paths,
            nam_path: cli.nam_path,
            ir_path: cli.ir_path,
            ir_partition_size: cli.ir_partition_size,
            ir_normalize: cli.ir_normalize,
        },
        input_gain_db: cli.input_gain_db,
        output_volume_db: cli.output_volume_db,
        amp_bypass: cli.bypass_amp,
        ir_bypass: cli.bypass_ir,
        initial_preset,
        initial_preset_name,
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Amp-rs — Guitar Amp Simulator")
            .with_inner_size([740.0, 820.0])
            .with_min_inner_size([600.0, 520.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Amp-rs",
        options,
        Box::new(move |cc| Ok(Box::new(AmpApp::new(cc, launch)))),
    )
    .map_err(|err| anyhow!("GUI runtime error: {err}"))?;

    Ok(())
}

fn main() -> Result<()> {
    let cli = match parse_args() {
        Ok(cli) => cli,
        Err(err) => {
            win_console::attach_parent_console_if_needed();
            return Err(err);
        }
    };

    if cli.show_help {
        win_console::attach_parent_console_if_needed();
        print_help();
        return Ok(());
    }

    if cli.list_devices {
        win_console::attach_parent_console_if_needed();
        init_tracing();
        return run_list_devices();
    }

    if cli.cli_mode {
        let allocated_console = win_console::ensure_cli_console();
        init_tracing();
        let result = run_cli_mode(cli);
        if let Err(err) = result {
            if allocated_console {
                eprintln!("Error: {err:#}");
                eprintln!("Press Enter to exit...");
                let mut line = String::new();
                let _ = io::stdin().lock().read_line(&mut line);
                std::process::exit(1);
            }
            return Err(err);
        }
        return Ok(());
    }

    init_tracing();
    if let Err(err) = run_gui_mode(cli) {
        win_console::attach_parent_console_if_needed();
        return Err(err);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_default_gui_mode() {
        let cli = parse_args_from(Vec::<String>::new()).unwrap();
        assert!(!cli.show_help);
        assert!(!cli.cli_mode);
        assert!(!cli.list_devices);
    }

    #[test]
    fn parse_help_flag() {
        let cli = parse_args_from(["--help"]).unwrap();
        assert!(cli.show_help);

        let cli_short = parse_args_from(["-h"]).unwrap();
        assert!(cli_short.show_help);
    }

    #[test]
    fn parse_list_devices_and_cli_flags() {
        let list_cli = parse_args_from(["--list-devices"]).unwrap();
        assert!(list_cli.list_devices);
        assert!(!list_cli.cli_mode);

        let headless_cli = parse_args_from(["--cli", "--wasapi-out"]).unwrap();
        assert!(headless_cli.cli_mode);
        assert!(!headless_cli.list_devices);
    }

    #[test]
    fn parse_unknown_argument_returns_error() {
        let err = parse_args_from(["--unknown-flag"]).err().unwrap();
        assert!(err.to_string().contains("Unknown argument"));
    }
}

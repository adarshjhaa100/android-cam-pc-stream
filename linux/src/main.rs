//! Thin binary: parse, dispatch, run, and exit cleanly.

use std::io::IsTerminal as _;

use android_cam_recv::cli::{self, CliAction};
use android_cam_recv::config::Config;
use android_cam_recv::log::{Logger, LogLevel};
use android_cam_recv::net::{Receiver, ReceiverError};
use android_cam_recv::{ffi, log_info, log_warn, v4l2};

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match cli::parse(&arguments) {
        Ok(action) => run_action(action),
        Err(error) => {
            eprintln!("android-cam-recv: {}", error.message());
            eprintln!("try --help");
            std::process::exit(2);
        }
    }
}

fn run_action(action: CliAction) {
    match action {
        CliAction::ShowHelp => {
            print!("{}", cli::usage_text());
        }
        CliAction::ShowVersion => {
            println!("android-cam-recv {}", env!("CARGO_PKG_VERSION"));
        }
        CliAction::ProbeDevice(device_path) => {
            std::process::exit(probe_device(&device_path));
        }
        CliAction::ListDecoders => {
            std::process::exit(list_decoders());
        }
        CliAction::Run(config) => {
            run_receiver(*config);
        }
    }
}

fn probe_device(device_path: &std::path::Path) -> i32 {
    match v4l2::probe(device_path) {
        Ok(probe) => {
            println!(
                "{}: driver '{}' card '{}', output {}, streaming {}",
                probe.device_path.display(),
                probe.driver_text(),
                probe.card_text(),
                probe.is_video_output,
                probe.is_streaming
            );
            0
        }
        Err(error) => {
            eprintln!(
                "{}: {}",
                device_path.display(),
                error.message()
            );
            1
        }
    }
}

fn list_decoders() -> i32 {
    #[cfg(feature = "gstreamer")]
    {
        match android_cam_recv::pipeline::gst::list_decoders() {
            Ok(names) => {
                for name in names {
                    println!("{name}");
                }
                0
            }
            Err(error) => {
                eprintln!("cannot list decoders: {error:?}");
                1
            }
        }
    }
    #[cfg(not(feature = "gstreamer"))]
    {
        eprintln!("built without the gstreamer feature; rebuild with --features gstreamer");
        1
    }
}

fn run_receiver(config: Config) {
    let tui_enabled = !config.headless && std::io::stdout().is_terminal();
    init_logger(&config);
    ffi::install_signal_handlers();
    log_info!(
        "receiver {} starting, listen {}",
        env!("CARGO_PKG_VERSION"),
        config.listen_addr
    );
    log_info!(
        "token for the phone: {}",
        String::from_utf8_lossy(&config.token)
    );
    warn_about_device(&config);

    let receiver = match Receiver::start(config) {
        Ok(receiver) => receiver,
        Err(ReceiverError::LoggerMissing) => {
            eprintln!("android-cam-recv: logger missing; this is a bug");
            std::process::exit(1);
        }
        Err(ReceiverError::BindFailed(detail)) => {
            eprintln!("android-cam-recv: {detail}");
            std::process::exit(1);
        }
    };
    log_info!("listening on {}", receiver.listen_addr());

    if tui_enabled {
        android_cam_recv::diag::tui::run_tui(&receiver);
    } else {
        run_headless(&receiver);
    }
    receiver.stop();
}

fn init_logger(config: &Config) {
    let file_path = config.log_file.as_deref();
    let level = config.log_level;
    // A missing mirror file is not fatal; the terminal still gets logs.
    match Logger::new(file_path, level) {
        Ok(logger) => {
            logger.set_level_filter(level);
        }
        Err(error) => {
            eprintln!("android-cam-recv: log file unusable ({error:?}); continuing without it");
            let logger = Logger::new(None, level)
                .expect("logging without a file cannot fail at startup");
            logger.set_level_filter(level);
        }
    }
}

fn warn_about_device(config: &Config) {
    match v4l2::probe(&config.device_path) {
        Ok(probe) => {
            log_info!(
                "v4l2 device {} ready (card '{}')",
                config.device_path.display(),
                probe.card_text()
            );
        }
        Err(error) => {
            log_warn!(
                "v4l2 device {} unusable: {}; streaming will start but no app can open the camera",
                config.device_path.display(),
                error.message()
            );
        }
    }
}

fn run_headless(receiver: &Receiver) {
    let interval = std::time::Duration::from_secs(
        u64::from(receiver.config().stats_interval_seconds.max(1)),
    );
    loop {
        if receiver.is_stopping() || ffi::signal_shutdown_requested() {
            return;
        }
        std::thread::sleep(interval);
        let snapshot = receiver.snapshot();
        println!(
            "{} fps={:<3} bitrate={:<6} kbps rtt={:<4} ms dropped={:<4} queue={}/{}",
            snapshot.published_millis,
            snapshot.fps_receive,
            snapshot.bitrate_kbps,
            snapshot.rtt_ms,
            snapshot.frames_dropped_total,
            snapshot.queue_depth,
            snapshot.queue_capacity,
        );
    }
}

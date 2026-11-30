mod framebuffer;

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use fbshot::{Image, Region};

const USAGE: &str = "\
Usage: fbshot [--region x,y,w,h] [OUTPUT]

Capture the visible Akuma framebuffer. Requires host root.
OUTPUT defaults to /tmp/fbshot-<unix seconds>.png.
Use .ppm for binary PPM, or - to write PNG to stdout.
Use -h or --help to display this help.";

enum Format {
    Png,
    Ppm,
}

struct Options {
    output: Option<PathBuf>,
    region: Option<Region>,
}

fn parse_options() -> Result<Option<Options>, &'static str> {
    let mut options = Options {
        output: None,
        region: None,
    };
    let mut positional = false;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if !positional {
            match arg.to_str() {
                Some("-h" | "--help") => return Ok(None),
                Some("--") => {
                    positional = true;
                    continue;
                }
                Some("--region") => {
                    if options.region.is_some() {
                        return Err("--region may be specified only once");
                    }
                    let value = args.next().ok_or("--region requires x,y,w,h")?;
                    options.region = Some(parse_region(&value)?);
                    continue;
                }
                _ if arg != "-" && arg.as_encoded_bytes().starts_with(b"-") => {
                    return Err("unknown option (see --help)");
                }
                _ => {}
            }
        }
        if options.output.replace(arg.into()).is_some() {
            return Err("expected a single output path (see --help)");
        }
    }
    Ok(Some(options))
}

fn parse_region(value: &OsStr) -> Result<Region, &'static str> {
    const ERROR: &str = "--region requires four unsigned integers as x,y,w,h";
    let mut parts = value.to_str().ok_or(ERROR)?.split(',');
    let [Some(x), Some(y), Some(width), Some(height)] =
        std::array::from_fn(|_| parts.next().and_then(|part| part.parse::<u32>().ok()))
    else {
        return Err(ERROR);
    };
    if parts.next().is_some() {
        return Err(ERROR);
    }
    Ok(Region {
        x,
        y,
        width,
        height,
    })
}

fn write_image(image: &Image, format: Format, output: impl Write) -> Result<(), String> {
    match format {
        Format::Png => image.write_png(output).map_err(|error| error.to_string()),
        Format::Ppm => image.write_ppm(output).map_err(|error| error.to_string()),
    }
}

fn run() -> Result<(), String> {
    let Some(options) = parse_options()? else {
        println!("{USAGE}");
        return Ok(());
    };
    let automatic_path = options.output.is_none();
    let path = match options.output {
        Some(path) => path,
        None => {
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| "system clock is before the Unix epoch")?;
            PathBuf::from(format!("/tmp/fbshot-{}.png", time.as_secs()))
        }
    };
    let format = match path.extension() {
        Some(ext) if ext.eq_ignore_ascii_case("ppm") => Format::Ppm,
        Some(ext) if ext.eq_ignore_ascii_case("png") => Format::Png,
        None => Format::Png,
        Some(_) => return Err("output extension must be .png or .ppm".to_owned()),
    };
    let image = framebuffer::capture(options.region)?;
    let (width, height) = image.dimensions();
    if path.as_os_str() == "-" {
        write_image(&image, format, BufWriter::new(io::stdout().lock()))
            .map_err(|error| format!("could not write stdout: {error}"))?;
        eprintln!("Wrote stdout (-) ({width}x{height})");
    } else {
        let file = if automatic_path {
            File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
        } else {
            File::create(&path)
        }
        .map_err(|error| format!("could not create {path:?}: {error}"))?;
        write_image(&image, format, BufWriter::new(file))
            .map_err(|error| format!("could not write {path:?}: {error}"))?;
        eprintln!("Wrote {path:?} ({width}x{height})");
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fbshot: {error}");
            ExitCode::FAILURE
        }
    }
}

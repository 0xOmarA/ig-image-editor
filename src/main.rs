use std::{
    borrow::Cow,
    collections::HashMap,
    fs::File,
    io::{Write, stdout},
    path::{Path, PathBuf},
    process::Stdio,
    sync::LazyLock,
};

use anyhow::{Context as _, Result, bail};
use clap::Parser;
use futures::{FutureExt, future::try_join_all};
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tempdir::TempDir;
use tokio::{main, process::Command, sync::Semaphore};

#[main(flavor = "multi_thread", worker_threads = 16)]
pub async fn main() -> Result<()> {
    let cli = Cli::try_parse().context("Failed to parse CLI arguments")?;
    let font_context =
        FontContext::new().context("Failed to create the font context")?;
    let image_declarations = {
        let file = File::open(cli.json_image_declaration.as_path())
            .context("Failed to open the image declarations file")?;
        serde_json::from_reader::<_, Vec<ImageDeclaration>>(file)
            .context("Failed to deserialize image declarations")?
    };

    try_join_all(image_declarations.iter().map(|declaration| {
        process_image_declaration(declaration, &font_context, &cli).inspect(
            |result| match result {
                Ok(_) => {
                    let mut stdout = stdout().lock();
                    writeln!(
                        stdout,
                        "✅ Success: {} - {}",
                        declaration.title,
                        declaration.path.display()
                    )
                    .expect("Can't fail");
                }
                Err(err) => {
                    let mut stdout = stdout().lock();
                    writeln!(
                        stdout,
                        "❌ Failure: {} - {}: {:#}",
                        declaration.title,
                        declaration.path.display(),
                        err
                    )
                    .expect("Can't fail");
                }
            },
        )
    }))
    .await
    .context("Failed to process all of the images")?;

    Ok(())
}

pub async fn process_image_declaration(
    image_declaration: &ImageDeclaration,
    font_context: &FontContext,
    cli: &Cli,
) -> Result<()> {
    // The path in the image declaration is relative to the JSON file. So, we
    // need to canonicalize that path in order to be able to access the image.
    let image_path = cli
        .json_image_declaration
        .as_path()
        .canonicalize()
        .context(
            "Failed to canonicalize the path of the JSON image declaration",
        )?
        .parent()
        .context("JSON image declaration file doesn't have a parent directory")?
        .join(image_declaration.path.as_path())
        .canonicalize()
        .context(format!(
            "Image doesn't exist: {}",
            image_declaration.path.display()
        ))?;

    let exiftool_metadata = ExiftoolMetadata::new(image_path.as_path())
        .await
        .context("Exiftool metadata retrieval failed")?;
    let image_metadata = ImageMetadata::new(&exiftool_metadata)
        .await
        .context("Failed to get the image metadata")?;

    let title = format!("\u{201c}{}\u{201d}", image_declaration.title);
    let description = {
        let article = match image_metadata
            .camera_manufacturer
            .starts_with(['a', 'e', 'i', 'o', 'u'])
        {
            true => "an",
            false => "a",
        };

        let day_ith = match image_metadata.date_taken.day {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        };

        let month = match image_metadata.date_taken.month {
            1 => "January",
            2 => "February",
            3 => "March",
            4 => "April",
            5 => "May",
            6 => "June",
            7 => "July",
            8 => "August",
            9 => "September",
            10 => "October",
            11 => "November",
            12 => "December",
            _ => unreachable!(),
        };

        let (hour, am_or_pm) = if image_metadata.date_taken.hour + 12 >= 24 {
            (image_metadata.date_taken.hour - 12, "PM")
        } else {
            (image_metadata.date_taken.hour, "AM")
        };

        let city = image_metadata
            .address
            .city
            .or(image_metadata.address.town)
            .or(image_metadata.address.village)
            .or(image_metadata.address.county)
            .or(image_metadata.address.state)
            .unwrap_or_else(|| "Unknown City".to_string());

        let country = image_metadata
            .address
            .country
            .unwrap_or_else(|| "Unknown Country".to_string());

        let latitude_direction = match image_metadata.coordinates.0 {
            Latitude::North(_) => 'N',
            Latitude::South(_) => 'S',
        };
        let longitude_direction = match image_metadata.coordinates.1 {
            Longitude::East(_) => 'E',
            Longitude::West(_) => 'W',
        };

        format!(
            "Shot on {article} {} {}\n\
            On the {}{day_ith} of {month} of {} at {hour}:{} {am_or_pm}\n\
            in {city}, {country} - {:.6}° {latitude_direction}, {:.6}° {longitude_direction}",
            image_metadata.camera_manufacturer,
            image_metadata.camera_model,
            image_metadata.date_taken.day,
            image_metadata.date_taken.year,
            image_metadata.date_taken.minute,
            image_metadata.coordinates.0.as_ref(),
            image_metadata.coordinates.1.as_ref()
        )
    };

    let title_height = Command::new("magick")
        .arg("-background")
        .arg("none")
        .arg("-font")
        .arg(font_context.old_standard_tt_italic_path.as_path())
        .arg("-pointsize")
        .arg("152")
        .arg(format!("label:'{title}'"))
        .arg("-trim")
        .arg("-format")
        .arg("%[h]")
        .arg("info:")
        .output()
        .await
        .context("Failed to get the title height")
        .and_then(|output| {
            String::from_utf8(output.stdout)
                .context("Failed to interpret magick output as UTF8")
        })
        .and_then(|output| {
            output
                .parse::<usize>()
                .context("Failed to parse the size to a usize")
        })?;

    let line_top = 3430 + title_height + 50;
    let line_bottom = line_top + 3;
    let caption_y_coordinate = line_bottom + 50;

    let output_path = cli.output_directory.join(
        image_path
            .file_name()
            .context("Failed to get the image filename")?,
    );

    let exit_status = Command::new("magick")
        .arg(image_path.as_path())
        .arg("-font")
        .arg(font_context.old_standard_tt_italic_path.as_path())
        .arg("-pointsize")
        .arg("152")
        .arg("-fill")
        .arg("white")
        .arg("-gravity")
        .arg("North")
        .arg("-annotate")
        .arg("+0+3430")
        .arg(title)
        .arg("-fill")
        .arg("rgba(255,255,255,0.5)")
        .arg("-draw")
        .arg(format!("rectangle %[fx:(w-1275)/2],{line_top} %[fx:(w+1275)/2],{line_bottom}"))
        .arg("-font")
        .arg(font_context.sf_pro_display_path.as_path())
        .arg("-pointsize")
        .arg("56")
        .arg("-fill")
        .arg("white")
        .arg("-gravity")
        .arg("North")
        .arg("-annotate")
        .arg(format!("+0+{caption_y_coordinate}"))
        .arg(description)
        .arg(output_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to spawn the magick command")?
        .wait()
        .await
        .context("Failed to wait for the magick command to finish")?;

    if !exit_status.success() {
        bail!("Failed to generate the image")
    }

    Ok(())
}

/// This program allows for a quick and easy way to do simple edits to photos by
/// adding metadata to them as well as text.
///
/// It works by providing a JSON file of all of the photos to edit, the titles
/// to add to them and then it automatically extracts the metadata of the images
/// and then adds them as text to the images.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Parser)]
pub struct Cli {
    /// The path of the JSON file containing the image declarations.
    #[clap(short, long)]
    pub json_image_declaration: PathBuf,

    /// The path of the directory to output all of the images to. This directory
    /// must exist and will not be created if it doesn't already exist.
    ///
    /// A default value of `output` is used as the default output directory if
    /// not specified by the user.
    #[clap(short, long, default_value = "output")]
    pub output_directory: PathBuf,
}

pub struct FontContext {
    _tempdir: TempDir,
    pub sf_pro_display_path: PathBuf,
    pub old_standard_tt_italic_path: PathBuf,
}

impl FontContext {
    pub fn new() -> Result<Self> {
        const SF_PRO_DISPLAY: &[u8] =
            include_bytes!("../assets/SF-Pro-Display-Regular.otf");
        const OLD_STANDARD_TT_ITALIC: &[u8] =
            include_bytes!("../assets/OldStandard-Italic.ttf");

        let tempdir = TempDir::new("fonts")
            .context("Failed to create the temporary directory")?;

        let sf_pro_display_path = tempdir.path().join("sf_pro_display.otf");
        let old_standard_tt_italic_path =
            tempdir.path().join("old_standard_tt_italic.ttf");

        File::create(sf_pro_display_path.as_path())
            .context("Failed to create font file")?
            .write_all(SF_PRO_DISPLAY)
            .context("Failed to write the font to file")?;
        File::create(old_standard_tt_italic_path.as_path())
            .context("Failed to create font file")?
            .write_all(OLD_STANDARD_TT_ITALIC)
            .context("Failed to write the font to file")?;

        Ok(Self {
            _tempdir: tempdir,
            sf_pro_display_path,
            old_standard_tt_italic_path,
        })
    }
}

/// Image declaration objects found in the JSON file provided to the tool to
/// request edits to the image.
#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct ImageDeclaration {
    /// The title to the use for the image.
    pub title: String,

    /// The path of the image.
    #[serde(alias = "image_path")]
    pub path: PathBuf,
}

/// A struct of the exif tool metadata from the image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExiftoolMetadata(HashMap<String, String>);

impl ExiftoolMetadata {
    pub async fn new(image_path: impl AsRef<Path>) -> Result<Self> {
        static REGEX: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?m)^(?<key>[\w\s/-_]+?)\s*:\s(?<value>.*)$").unwrap()
        });

        let output_bytes = Command::new("exiftool")
            .arg(image_path.as_ref())
            .stdout(Stdio::piped())
            .output()
            .await
            .context("Failed to get the metadata from the exiftool command")?
            .stdout;
        let output = String::from_utf8(output_bytes)
            .context("exiftool output is not UTF8")?;

        let mut metadata = HashMap::new();
        let captures = REGEX.captures_iter(&output);
        for capture in captures {
            let key = capture.name("key").unwrap().as_str().to_string();
            let value = capture.name("value").unwrap().as_str().to_string();
            metadata.insert(key, value);
        }

        Ok(Self(metadata))
    }

    pub fn get(&self, key: impl AsRef<str>) -> Option<&String> {
        self.0.get(key.as_ref())
    }
}

/// A struct that holds the metadata of the image.
pub struct ImageMetadata {
    /// The manufacturer of the camera. For example: Canon, Nikon, Apple.
    pub camera_manufacturer: String,

    /// The model of the camera that took the photo. For example: 15 Pro Max,
    /// 600D, 5D Mark III.
    pub camera_model: String,

    /// The coordinates of the image of where it was taken.
    pub coordinates: (Latitude, Longitude),

    /// Date time information on when the picture was taken.
    pub date_taken: DateTime,

    /// The address that the photo was taken at.
    pub address: Address,
}

impl ImageMetadata {
    pub async fn new(exiftool_metadata: &ExiftoolMetadata) -> Result<Self> {
        static COORDINATE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?m)(?<degrees>\d+(.\d+)?) deg (?<minutes>\d+(.\d+)?)' (?<seconds>\d+(.\d+)?)\" (?<direction>[NESW])"#).unwrap()
        });
        static DATE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?m)(?<year>\d{4}):(?<month>\d{2}):(?<day>\d{2}) (?<hour>\d{2}):(?<minute>\d{2}):(?<seconds>\d{2})").unwrap()
        });

        let camera_manufacturer = exiftool_metadata
            .get("Make")
            .context("Failed to get camera make")?
            .clone();
        let camera_model = exiftool_metadata
            .get("Camera Model Name")
            .context("Failed to get camera model")?
            .clone();
        let latitude = exiftool_metadata
            .get("GPS Latitude")
            .context("Failed to get the gps latitude")?
            .clone();
        let longitude = exiftool_metadata
            .get("GPS Longitude")
            .context("Failed to get the gps longitude")?
            .clone();
        let date_taken = exiftool_metadata
            .get("Date Created")
            .context("Failed to get the date of the image")?
            .clone();

        let latitude = {
            let captures = COORDINATE_REGEX
                .captures(&latitude)
                .context("Failed to match the coordinate regex")?;
            let degrees = captures
                .name("degrees")
                .unwrap()
                .as_str()
                .parse::<f64>()
                .unwrap();
            let minutes = captures
                .name("minutes")
                .unwrap()
                .as_str()
                .parse::<f64>()
                .unwrap();
            let seconds = captures
                .name("seconds")
                .unwrap()
                .as_str()
                .parse::<f64>()
                .unwrap();
            let direction = captures.name("direction").unwrap().as_str();

            let decimal_degrees =
                degrees + (minutes / 60.0) + (seconds / 3600.0);

            match direction {
                "N" => Latitude::North(decimal_degrees),
                "S" => Latitude::South(-decimal_degrees),
                _ => unreachable!(),
            }
        };
        let longitude = {
            let captures = COORDINATE_REGEX
                .captures(&longitude)
                .context("Failed to match the coordinate regex")?;
            let degrees = captures
                .name("degrees")
                .unwrap()
                .as_str()
                .parse::<f64>()
                .unwrap();
            let minutes = captures
                .name("minutes")
                .unwrap()
                .as_str()
                .parse::<f64>()
                .unwrap();
            let seconds = captures
                .name("seconds")
                .unwrap()
                .as_str()
                .parse::<f64>()
                .unwrap();
            let direction = captures.name("direction").unwrap().as_str();

            let decimal_degrees =
                degrees + (minutes / 60.0) + (seconds / 3600.0);

            match direction {
                "E" => Longitude::East(decimal_degrees),
                "W" => Longitude::West(-decimal_degrees),
                _ => unreachable!(),
            }
        };
        let date_taken = {
            let captures = DATE_REGEX
                .captures(&date_taken)
                .context("Failed to match the date regex")?;

            let year = captures
                .name("year")
                .unwrap()
                .as_str()
                .parse::<u16>()
                .unwrap();
            let month = captures
                .name("month")
                .unwrap()
                .as_str()
                .parse::<u8>()
                .unwrap();
            let day = captures
                .name("day")
                .unwrap()
                .as_str()
                .parse::<u8>()
                .unwrap();
            let hour = captures
                .name("hour")
                .unwrap()
                .as_str()
                .parse::<u8>()
                .unwrap();
            let minute = captures
                .name("minute")
                .unwrap()
                .as_str()
                .parse::<u8>()
                .unwrap();
            let seconds = captures
                .name("seconds")
                .unwrap()
                .as_str()
                .parse::<u8>()
                .unwrap();

            DateTime {
                year,
                month,
                day,
                hour,
                minute,
                seconds,
            }
        };
        let address = Address::new(latitude, longitude)
            .await
            .context("Failed to get the address from the coordinates")?;

        Ok(Self {
            camera_manufacturer,
            camera_model,
            coordinates: (latitude, longitude),
            date_taken,
            address,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub seconds: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Address {
    pub suburb: Option<String>,
    pub city: Option<String>,
    pub town: Option<String>,
    pub village: Option<String>,
    pub county: Option<String>,
    pub country: Option<String>,
    pub state: Option<String>,
}

impl Address {
    pub async fn new(latitude: Latitude, longitude: Longitude) -> Result<Self> {
        #[derive(Clone, Debug, Serialize, Deserialize)]
        struct CoordinatesReverseQueryParams {
            pub format: Cow<'static, str>,

            #[serde(rename = "lat")]
            pub latitude: f64,

            #[serde(rename = "lon")]
            pub longitude: f64,

            #[serde(rename = "addressdetails")]
            pub address_details: u8,

            #[serde(rename = "accept-language")]
            pub accepted_language: Cow<'static, str>,
        }

        #[derive(Clone, Debug, Serialize, Deserialize)]
        struct NominatimResponse {
            address: Address,
        }

        static CLIENT: LazyLock<Client> = LazyLock::new(Client::new);
        static SEMAPHORE: LazyLock<Semaphore> =
            LazyLock::new(|| Semaphore::new(2));

        let _guard = SEMAPHORE.acquire().await.context("poisoned")?;

        let response_text = CLIENT
            .get("https://nominatim.openstreetmap.org/reverse")
            .query(&CoordinatesReverseQueryParams {
                format: "json".into(),
                latitude: *latitude.as_ref(),
                longitude: *longitude.as_ref(),
                address_details: 1,
                accepted_language: "en".into(),
            })
            .header("User-Agent", "programmatic-client/1.0")
            .header("Accept-Language", "en")
            .send()
            .await
            .context("Request for coordinate information failed")?
            .text()
            .await
            .context("Failed to get the text in the response body")?;

        serde_json::from_str::<NominatimResponse>(&response_text)
            .context(format!(
                "Failed to deserialize the response body: {response_text}"
            ))
            .map(|response| response.address)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Latitude {
    North(f64),
    South(f64),
}

impl AsRef<f64> for Latitude {
    fn as_ref(&self) -> &f64 {
        match self {
            Self::North(value) | Self::South(value) => value,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Longitude {
    East(f64),
    West(f64),
}

impl AsRef<f64> for Longitude {
    fn as_ref(&self) -> &f64 {
        match self {
            Self::East(value) | Self::West(value) => value,
        }
    }
}

/*
use std::{
    borrow::Cow,
    fs::File,
    io::{BufReader, Write, stdout},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{LazyLock, Mutex},
};

use anyhow::{Context, Error, Result, bail};
use clap::Parser;
use exif::DateTime;
use magick_rust::{
    CompositeOperator, DrawingWand, MagickError, MagickWand, PixelWand,
    magick_wand_genesis,
};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};

fn main() -> Result<()> {
    magick_wand_genesis();

    let cli = Cli::try_parse().context("Failed to parse CLI arguments")?;
    let image_declarations = {
        let file = File::open(cli.json_image_declaration.as_path())
            .context("Failed to open the image declarations file")?;
        serde_json::from_reader::<_, Vec<ImageDeclaration>>(file)
            .context("Failed to deserialize image declarations")?
    };

    image_declarations
        .par_iter()
        .try_for_each(|image_declaration| {
            handle_image_declaration(image_declaration, &cli)
                .inspect(|_| {
                    let mut stdout = stdout().lock();
                    writeln!(
                        stdout,
                        "✅ Success: {} - {}",
                        image_declaration.title,
                        image_declaration.path.display()
                    )
                    .expect("Can't fail");
                })
                .inspect_err(|err| {
                    let mut stdout = stdout().lock();
                    writeln!(
                        stdout,
                        "❌ Failure: {} - {}: {:#}",
                        image_declaration.title,
                        image_declaration.path.display(),
                        err
                    )
                    .expect("Can't fail");
                })
        })?;

    Ok(())
}

pub fn handle_image_declaration(
    image_declaration: &ImageDeclaration,
    cli: &Cli,
) -> Result<()> {
    // The path in the image declaration is relative to the JSON file. So, we
    // need to canonicalize that path in order to be able to access the image.
    let image_path = cli
        .json_image_declaration
        .as_path()
        .canonicalize()
        .context(
            "Failed to canonicalize the path of the JSON image declaration",
        )?
        .parent()
        .context("JSON image declaration file doesn't have a parent directory")?
        .join(image_declaration.path.as_path())
        .canonicalize()
        .context(format!(
            "Image doesn't exist: {}",
            image_declaration.path.display()
        ))?;

    // let image_metadata = ImageMetadata::new(image_path.as_path())
    //     .context("Failed to read the image metadata")?;

    let mut wand = MagickWand::new();
    wand.read_image(image_path.as_path().to_str().unwrap())
        .context("Failed to read the image in magick wand")?;

    let mut draw = DrawingWand::new();

    // Text color
    let mut fill = PixelWand::new();
    fill.set_color("white")?;
    draw.set_fill_color(&fill);

    // Size (points). Optionally set a font: draw.set_font("/path/to/font.ttf")?;
    draw.set_font_size(48.0);

    // x,y are pixels; y is the baseline of the text
    draw.draw_annotation(40.0, 60.0, &image_declaration.title)?;

    // Apply drawing to the image
    wand.draw_image(&draw)?;

    wand.write_image(
        cli.output_directory
            .join(format!("{}.png", image_path.file_name().unwrap().display()))
            .to_str()
            .unwrap(),
    )?;

    Ok(())
}

/// This program allows for a quick and easy way to do simple edits to photos by
/// adding metadata to them as well as text.
///
/// It works by providing a JSON file of all of the photos to edit, the titles
/// to add to them and then it automatically extracts the metadata of the images
/// and then adds them as text to the images.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Parser)]
pub struct Cli {
    /// The path of the JSON file containing the image declarations.
    #[clap(short, long)]
    pub json_image_declaration: PathBuf,

    /// The path of the directory to output all of the images to. This directory
    /// must exist and will not be created if it doesn't already exist.
    ///
    /// A default value of `output` is used as the default output directory if
    /// not specified by the user.
    #[clap(short, long, default_value = "output")]
    pub output_directory: PathBuf,
}

/// Image declaration objects found in the JSON file provided to the tool to
/// request edits to the image.
#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct ImageDeclaration {
    /// The title to the use for the image.
    pub title: String,

    /// The path of the image.
    pub path: PathBuf,
}

/// A struct that holds the metadata of the image.
pub struct ImageMetadata {
    /// The manufacturer of the camera. For example: Canon, Nikon, Apple.
    pub camera_manufacturer: String,

    /// The model of the camera that took the photo. For example: 15 Pro Max,
    /// 600D, 5D Mark III.
    pub camera_model: String,

    /// The coordinates of the image of where it was taken.
    pub coordinates: (Latitude, Longitude),

    /// Date time information on when the picture was taken.
    pub date_taken: DateTime,

    /// The address that the photo was taken at.
    pub address: Address,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Address {
    pub suburb: Option<String>,
    pub city: Option<String>,
    pub town: Option<String>,
    pub village: Option<String>,
    pub county: Option<String>,
    pub country: Option<String>,
    pub state: Option<String>,
}

impl ImageMetadata {
    pub fn new(image_path: impl AsRef<Path>) -> Result<Self> {
        /// Gets the value of one of the metadata fields that the image contains
        /// within it.
        fn get_exif_field_value(
            tag: exif::Tag,
            exif: &exif::Exif,
        ) -> Result<String> {
            exif.get_field(tag, exif::In::PRIMARY)
                .map(|field| field.display_value().with_unit(exif).to_string())
                .map(|field_value| field_value.replace("\"", ""))
                .context(format!("Failed to get the field: {tag}"))
        }

        /// Parses the GPS coordinates from the string format that they're
        /// provided in in the exif metadata into coordinates that the program
        /// can understand and make use of.
        fn parse_gps_coordinate(
            coordinate: impl AsRef<str>,
        ) -> Result<Coordinate> {
            static REGEX: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?<degrees>\d*(.\d*)?) deg (?<minutes>\d*(.\d*)?) min (?<seconds>\d*(.\d*)?) sec (?<direction>[NESW])").unwrap()
            });

            let captures = REGEX.captures(coordinate.as_ref())
                .context("Provided string is not a valid coordinate in the degrees, minutes, seconds, ref system")?;

            let degrees = captures
                .name("degrees")
                .context("Failed to get the degrees")?
                .as_str()
                .parse::<f64>()
                .context("Failed to parse degrees to f64")?;
            let minutes = captures
                .name("minutes")
                .context("Failed to get the minutes")?
                .as_str()
                .parse::<f64>()
                .context("Failed to parse minutes to f64")?;
            let seconds = captures
                .name("seconds")
                .context("Failed to get the seconds")?
                .as_str()
                .parse::<f64>()
                .context("Failed to parse seconds to f64")?;
            let direction = captures
                .name("direction")
                .context("Failed to get the direction")?
                .as_str();

            let decimal_degrees =
                degrees + (minutes / 60.0) + (seconds / 3600.0);

            Ok(match direction {
                "N" => Coordinate::North(decimal_degrees),
                "E" => Coordinate::East(decimal_degrees),
                "S" => Coordinate::South(-decimal_degrees),
                "W" => Coordinate::West(-decimal_degrees),
                _ => unreachable!(),
            })
        }

        fn get_image_address(
            longitude: Longitude,
            latitude: Latitude,
        ) -> Result<Address> {
            #[derive(Clone, Debug, Serialize, Deserialize)]
            struct CoordinatesReverseQueryParams {
                pub format: Cow<'static, str>,

                #[serde(rename = "lat")]
                pub latitude: f64,

                #[serde(rename = "lon")]
                pub longitude: f64,

                #[serde(rename = "addressdetails")]
                pub address_details: u8,

                #[serde(rename = "accept-language")]
                pub accepted_language: Cow<'static, str>,
            }

            #[derive(Clone, Debug, Serialize, Deserialize)]
            struct NominatimResponse {
                address: Address,
            }

            static REQWEST_CLIENT: LazyLock<reqwest::blocking::Client> =
                LazyLock::new(reqwest::blocking::Client::new);

            static MUTEX: LazyLock<Mutex<()>> =
                LazyLock::new(|| Mutex::new(()));

            let _guard = MUTEX.lock().expect("poisoned");

            let response_text = REQWEST_CLIENT
                .get("https://nominatim.openstreetmap.org/reverse")
                .query(&CoordinatesReverseQueryParams {
                    format: "json".into(),
                    latitude: *latitude.as_ref(),
                    longitude: *longitude.as_ref(),
                    address_details: 1,
                    accepted_language: "en".into(),
                })
                .header("User-Agent", "programmatic-client/1.0")
                .header("Accept-Language", "en")
                .send()
                .context("Request for coordinate information failed")?
                .text()
                .context("Failed to get the text in the response body")?;

            serde_json::from_str::<NominatimResponse>(&response_text)
                .context(format!(
                    "Failed to deserialize the response body: {response_text}"
                ))
                .map(|response| response.address)
        }

        let file =
            File::open(image_path).context("Failed to open the image file")?;
        let mut bufreader = BufReader::new(&file);
        let exifreader = exif::Reader::new();
        let exif = exifreader.read_from_container(&mut bufreader)?;

        let camera_manufacturer = get_exif_field_value(exif::Tag::Make, &exif)?;
        let camera_model = get_exif_field_value(exif::Tag::Model, &exif)?;
        let gps_latitude_raw =
            get_exif_field_value(exif::Tag::GPSLatitude, &exif)?;
        let gps_longitude_raw =
            get_exif_field_value(exif::Tag::GPSLongitude, &exif)?;
        let date_time =
            get_exif_field_value(exif::Tag::DateTimeOriginal, &exif)?;

        let latitude = parse_gps_coordinate(gps_latitude_raw.as_str())
            .context("Failed to parse the latitude")
            .and_then(Latitude::try_from)?;
        let longitude = parse_gps_coordinate(gps_longitude_raw.as_str())
            .context("Failed to parse the longitude")
            .and_then(Longitude::try_from)?;
        let date_time =
            DateTime::from_ascii(date_time.replace("-", ":").as_bytes())
                .context("Failed to parse the date time")?;

        let address = get_image_address(longitude, latitude)
            .context("Failed to get the image's address")?;

        Ok(Self {
            camera_manufacturer,
            camera_model,
            coordinates: (latitude, longitude),
            date_taken: date_time,
            address,
        })
    }

    pub fn new_using_exif_tool(image_path: impl AsRef<Path>) -> Result<Self> {
        static REGEX: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?U)(?<key>[\w\s/]+?)\s*:\s+(?<value>.*)\n").unwrap()
        });

        let exiftool_output = Command::new("exiftool")
            .arg(image_path.as_ref())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .context("exiftool failed to find the metadata of the image")
            .and_then(|output| {
                String::from_utf8(output.stdout)
                    .context("Failed to read the exiftool output as utf8")
            })?;

        todo!()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Coordinate {
    North(f64),
    South(f64),
    East(f64),
    West(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Latitude {
    North(f64),
    South(f64),
}

impl AsRef<f64> for Latitude {
    fn as_ref(&self) -> &f64 {
        match self {
            Self::North(value) | Self::South(value) => value,
        }
    }
}

impl TryFrom<Coordinate> for Latitude {
    type Error = Error;

    fn try_from(value: Coordinate) -> Result<Self> {
        match value {
            Coordinate::North(value) => Ok(Self::North(value)),
            Coordinate::South(value) => Ok(Self::South(value)),
            _ => bail!("Invalid latitude measurement: {value:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Longitude {
    East(f64),
    West(f64),
}

impl TryFrom<Coordinate> for Longitude {
    type Error = Error;

    fn try_from(value: Coordinate) -> Result<Self> {
        match value {
            Coordinate::East(value) => Ok(Self::East(value)),
            Coordinate::West(value) => Ok(Self::West(value)),
            _ => bail!("Invalid longitude measurement: {value:?}"),
        }
    }
}

impl AsRef<f64> for Longitude {
    fn as_ref(&self) -> &f64 {
        match self {
            Self::East(value) | Self::West(value) => value,
        }
    }
}
*/

use std::path::PathBuf;

use clap::{ArgAction, Parser};

use crate::config::{
    ConfigSource, GraphicsProtocol, PartialConfig, PartialRenderConfig, PartialViewConfig,
    PartialWatchConfig,
};
use crate::error::{AppError, AppResult};
use crate::pdf::{InputSource, PdfDocument};
use crate::viewport::LayoutMode;

#[derive(Debug, Clone, PartialEq)]
pub struct CliOptions {
    pub input: InputSource,
    pub config: ConfigSource,
    pub overrides: PartialConfig,
}

impl CliOptions {
    pub fn validate(&self, stdin_is_terminal: bool) -> AppResult<()> {
        match &self.input {
            InputSource::File(path) => PdfDocument::validate_path(path),
            InputSource::Stdin => {
                if self.overrides.watch.enabled == Some(true) {
                    return Err(AppError::invalid_argument(
                        "--watch cannot be used when reading from stdin",
                    ));
                }
                PdfDocument::validate_stdin_is_piped(stdin_is_terminal)
            }
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    version,
    about = "PDF viewer for the terminal",
    disable_version_flag = true
)]
struct Cli {
    #[arg(short = 'v', long, action = ArgAction::Version, help = "Print version")]
    version: Option<bool>,
    #[arg(
        short,
        long,
        value_name = "PATH",
        conflicts_with = "no_config",
        help = "Read configuration from PATH"
    )]
    config: Option<PathBuf>,
    #[arg(long, help = "Do not read a configuration file")]
    no_config: bool,
    #[arg(
        short,
        long,
        conflicts_with = "no_watch",
        help = "Reload the displayed PDF when the file changes"
    )]
    watch: bool,
    #[arg(long, help = "Do not watch the input PDF for changes")]
    no_watch: bool,
    #[arg(short, long, value_name = "N", help = "Open the PDF at page N")]
    page: Option<usize>,
    #[arg(
        short,
        long,
        value_name = "RATIO",
        help = "Set the initial zoom ratio relative to fit"
    )]
    zoom: Option<f32>,
    #[arg(short, long, value_enum, help = "Set the initial page layout")]
    layout: Option<LayoutMode>,
    #[arg(
        long,
        value_enum,
        value_name = "PROTOCOL",
        help = "Set the terminal graphics protocol"
    )]
    graphics_protocol: Option<GraphicsProtocol>,
    #[arg(value_name = "FILE", help = "PDF file path, or '-' to read from stdin")]
    pdf_path: PathBuf,
}

pub fn parse() -> CliOptions {
    parse_cli(Cli::parse())
}

fn parse_cli(cli: Cli) -> CliOptions {
    let config = if cli.no_config {
        ConfigSource::Disabled
    } else if let Some(path) = cli.config {
        ConfigSource::Path(path)
    } else {
        ConfigSource::Default
    };

    let input = InputSource::from_arg(cli.pdf_path);

    CliOptions {
        input,
        config,
        overrides: PartialConfig {
            render: PartialRenderConfig {
                graphics_protocol: cli.graphics_protocol,
            },
            view: PartialViewConfig {
                initial_page: cli.page,
                initial_zoom: cli.zoom,
                initial_layout: cli.layout,
                ..PartialViewConfig::default()
            },
            watch: PartialWatchConfig {
                enabled: if cli.watch {
                    Some(true)
                } else if cli.no_watch {
                    Some(false)
                } else {
                    None
                },
            },
            ..PartialConfig::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::{Parser, error::ErrorKind};

    use crate::config::{ConfigSource, GraphicsProtocol};
    use crate::error::AppError;
    use crate::pdf::InputSource;
    use crate::viewport::LayoutMode;

    use super::{Cli, parse_cli};

    #[test]
    fn parse_cli_flags_and_rejects_invalid_combinations() {
        let cli = Cli::try_parse_from([
            "pvf",
            "-w",
            "-p",
            "10",
            "-z",
            "1.25",
            "-l",
            "spread",
            "--graphics-protocol",
            "kitty",
            "sample.pdf",
        ])
        .expect("valid flags should parse");
        let opts = parse_cli(cli);
        assert_eq!(opts.input, InputSource::File(PathBuf::from("sample.pdf")));
        assert_eq!(opts.config, ConfigSource::Default);
        assert_eq!(opts.overrides.watch.enabled, Some(true));
        assert_eq!(opts.overrides.view.initial_page, Some(10));
        assert_eq!(opts.overrides.view.initial_zoom, Some(1.25));
        assert_eq!(opts.overrides.view.initial_layout, Some(LayoutMode::Spread));
        assert_eq!(
            opts.overrides.render.graphics_protocol,
            Some(GraphicsProtocol::Kitty)
        );

        let err = Cli::try_parse_from(["pvf", "-v"]).expect_err("version flag");
        assert_eq!(err.kind(), ErrorKind::DisplayVersion);
        assert!(Cli::try_parse_from(["pvf"]).is_err());
        assert!(
            Cli::try_parse_from(["pvf", "--config", "pvf.toml", "--no-config", "sample.pdf"])
                .is_err()
        );
        assert!(Cli::try_parse_from(["pvf", "--watch", "--no-watch", "sample.pdf"]).is_err());
    }

    #[test]
    fn parse_cli_handles_stdin_dash_literal_path_and_watch_rejection() {
        for argv in [&["pvf", "-"][..], &["pvf", "--", "-"][..]] {
            let cli = Cli::try_parse_from(argv).expect("stdin dash should parse");
            let opts = parse_cli(cli);
            assert_eq!(opts.input, InputSource::Stdin);
            assert!(opts.validate(false).is_ok());
            assert!(matches!(
                opts.validate(true),
                Err(AppError::InvalidArgument(msg)) if msg.contains("pipe a PDF into stdin")
            ));
        }

        let dot_slash_dash = Cli::try_parse_from(["pvf", "./-"]).expect("./- should parse as file");
        assert_eq!(
            parse_cli(dot_slash_dash).input,
            InputSource::File(PathBuf::from("./-"))
        );

        let watch_stdin =
            parse_cli(Cli::try_parse_from(["pvf", "-w", "-"]).expect("-w - should parse"));
        let err = watch_stdin
            .validate(false)
            .expect_err("explicit watch with stdin must be rejected");
        assert!(matches!(
            err,
            AppError::InvalidArgument(msg) if msg.contains("--watch") && msg.contains("stdin")
        ));

        let no_watch_stdin = parse_cli(
            Cli::try_parse_from(["pvf", "--no-watch", "-"]).expect("--no-watch - should parse"),
        );
        assert_eq!(no_watch_stdin.input, InputSource::Stdin);
        assert_eq!(no_watch_stdin.overrides.watch.enabled, Some(false));
        assert!(no_watch_stdin.validate(false).is_ok());
    }
}

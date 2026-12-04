use std::path::PathBuf;

use clap::{ArgAction, Parser};

use crate::config::{
    ConfigSource, GraphicsProtocol, PartialConfig, PartialRenderConfig, PartialViewConfig,
    PartialWatchConfig,
};
use crate::viewport::LayoutMode;

#[derive(Debug, Clone, PartialEq)]
pub struct CliOptions {
    pub pdf_path: PathBuf,
    pub config: ConfigSource,
    pub overrides: PartialConfig,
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
    #[arg(value_name = "FILE")]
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

    CliOptions {
        pdf_path: cli.pdf_path,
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
        assert_eq!(opts.pdf_path, PathBuf::from("sample.pdf"));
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
}

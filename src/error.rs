pub type AppResult<T> = Result<T, AppError>;

#[derive(thiserror::Error, Debug)]
pub enum AppError {
    #[error("I/O error while {context}: {source}")]
    Io {
        #[source]
        source: std::io::Error,
        context: String,
    },
    #[error("{0}")]
    Config(String),
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
}

impl From<std::io::Error> for AppError {
    fn from(source: std::io::Error) -> Self {
        Self::Io {
            source,
            context: "performing terminal I/O".to_string(),
        }
    }
}

impl AppError {
    pub fn io_with_context(source: std::io::Error, context: impl Into<String>) -> Self {
        Self::Io {
            source,
            context: context.into(),
        }
    }

    pub fn config(message: impl Into<String>) -> Self {
        Self::Config(message.into())
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::InvalidArgument(message.into())
    }

    pub fn page_out_of_range(page: usize, page_count: usize) -> Self {
        debug_assert!(page_count > 0);
        let message = format!("page {page} is out of range (1-{page_count})");
        Self::invalid_argument(message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::Unsupported(message.into())
    }
}

#[cfg(test)]
mod tests {
    use super::AppError;

    #[test]
    fn page_out_of_range_uses_human_friendly_range() {
        assert_eq!(
            AppError::page_out_of_range(999, 42).to_string(),
            "invalid argument: page 999 is out of range (1-42)"
        );
        assert_eq!(
            AppError::page_out_of_range(3, 1).to_string(),
            "invalid argument: page 3 is out of range (1-1)"
        );
    }
}

//! Streaming serialization to caller-owned writers.

use crate::extractor::PageRecord;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    error::Error,
    fmt,
    io::{self, Write},
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Json,
    Ndjson,
    Csv,
}

#[derive(Debug)]
pub enum ExportError {
    Io(io::Error),
    Json(serde_json::Error),
    Csv(::csv::Error),
    InvalidColumns,
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Json(error) => write!(f, "{error}"),
            Self::Csv(error) => write!(f, "{error}"),
            Self::InvalidColumns => write!(
                f,
                "CSV field columns must be unique and cannot be source_url or title"
            ),
        }
    }
}
impl Error for ExportError {}

impl ExportError {
    pub fn is_broken_pipe(&self) -> bool {
        match self {
            Self::Io(error) => error.kind() == io::ErrorKind::BrokenPipe,
            Self::Json(error) => error.io_error_kind() == Some(io::ErrorKind::BrokenPipe),
            Self::Csv(error) => {
                matches!(error.kind(), ::csv::ErrorKind::Io(io_error) if io_error.kind() == io::ErrorKind::BrokenPipe)
            }
            Self::InvalidColumns => false,
        }
    }
}

impl From<io::Error> for ExportError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
impl From<serde_json::Error> for ExportError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}
impl From<::csv::Error> for ExportError {
    fn from(error: ::csv::Error) -> Self {
        Self::Csv(error)
    }
}

enum Sink<W: Write> {
    Json {
        writer: W,
        first: bool,
    },
    Ndjson(W),
    Csv {
        writer: Box<::csv::Writer<W>>,
        columns: Vec<String>,
    },
}

/// Writes records incrementally. Call finish to close JSON arrays and flush buffers.
pub struct RecordWriter<W: Write> {
    sink: Sink<W>,
}

impl<W: Write> RecordWriter<W> {
    /// CSV columns name fields in the record; source_url and title are always first.
    pub fn new(
        mut writer: W,
        format: OutputFormat,
        columns: Vec<String>,
    ) -> Result<Self, ExportError> {
        let sink = match format {
            OutputFormat::Json => {
                writer.write_all(b"[")?;
                Sink::Json {
                    writer,
                    first: true,
                }
            }
            OutputFormat::Ndjson => Sink::Ndjson(writer),
            OutputFormat::Csv => {
                let mut seen = std::collections::HashSet::new();
                if columns
                    .iter()
                    .any(|name| name == "source_url" || name == "title" || !seen.insert(name))
                {
                    return Err(ExportError::InvalidColumns);
                }
                let mut writer = ::csv::WriterBuilder::new()
                    .has_headers(false)
                    .from_writer(writer);
                writer.write_record(
                    ["source_url", "title"]
                        .into_iter()
                        .chain(columns.iter().map(String::as_str)),
                )?;
                Sink::Csv {
                    writer: Box::new(writer),
                    columns,
                }
            }
        };
        Ok(Self { sink })
    }

    pub fn write_record(&mut self, record: &PageRecord) -> Result<(), ExportError> {
        match &mut self.sink {
            Sink::Json { writer, first } => {
                if !*first {
                    writer.write_all(b",")?;
                }
                serde_json::to_writer(&mut *writer, record)?;
                *first = false;
            }
            Sink::Ndjson(writer) => {
                serde_json::to_writer(&mut *writer, record)?;
                writer.write_all(b"\n")?;
            }
            Sink::Csv { writer, columns } => {
                let mut row = vec![
                    record.source_url.clone(),
                    record.title.clone().unwrap_or_default(),
                ];
                for column in columns {
                    row.push(match record.fields.get(column) {
                        None | Some(Value::Null) => String::new(),
                        Some(Value::String(value)) => value.clone(),
                        Some(value) => serde_json::to_string(value)?,
                    });
                }
                writer.write_record(row)?;
            }
        }
        Ok(())
    }

    /// Flush buffered output, useful for live NDJSON or CSV consumers.
    pub fn flush(&mut self) -> Result<(), ExportError> {
        match &mut self.sink {
            Sink::Json { writer, .. } | Sink::Ndjson(writer) => writer.flush()?,
            Sink::Csv { writer, .. } => writer.flush()?,
        }
        Ok(())
    }

    pub fn finish(self) -> Result<W, ExportError> {
        match self.sink {
            Sink::Json { mut writer, .. } => {
                writer.write_all(b"]\n")?;
                writer.flush()?;
                Ok(writer)
            }
            Sink::Ndjson(mut writer) => {
                writer.flush()?;
                Ok(writer)
            }
            Sink::Csv { mut writer, .. } => {
                writer.flush()?;
                writer
                    .into_inner()
                    .map_err(|error| ExportError::Io(error.into_error()))
            }
        }
    }
}

use super::selector::text;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

static TABLES: LazyLock<Selector> = LazyLock::new(|| Selector::parse("table").unwrap());
static ROWS: LazyLock<Selector> = LazyLock::new(|| Selector::parse("tr").unwrap());
static CELLS: LazyLock<Selector> = LazyLock::new(|| Selector::parse("th, td").unwrap());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Table {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

pub fn extract_tables(document: &Html) -> Vec<Table> {
    document
        .select(&TABLES)
        .map(|table| {
            let mut result = Table {
                headers: Vec::new(),
                rows: Vec::new(),
            };
            for row in table.select(&ROWS) {
                // Exclude rows belonging to nested tables.
                let nearest_table = row
                    .ancestors()
                    .filter_map(scraper::ElementRef::wrap)
                    .find(|ancestor| ancestor.value().name() == "table");
                if nearest_table != Some(table) {
                    continue;
                }
                let cells: Vec<_> = row
                    .select(&CELLS)
                    .filter(|cell| {
                        cell.ancestors()
                            .filter_map(scraper::ElementRef::wrap)
                            .find(|ancestor| ancestor.value().name() == "tr")
                            == Some(row)
                    })
                    .collect();
                if cells.is_empty() {
                    continue;
                }
                let is_header = result.headers.is_empty()
                    && result.rows.is_empty()
                    && cells.iter().all(|cell| cell.value().name() == "th");
                let values = cells.into_iter().map(text).collect();
                if is_header {
                    result.headers = values;
                } else {
                    result.rows.push(values);
                }
            }
            result
        })
        .collect()
}

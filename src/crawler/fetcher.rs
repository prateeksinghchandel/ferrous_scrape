#[derive(Debug)]
pub struct FetchedPage {
    pub page_address: String,
    pub status_code: u16,
    pub content_type: Option<String>,
    pub final_address: String,
    pub body: String,
}

pub async fn load_text(url: &str) -> Result<FetchedPage, reqwest::Error> {
    let response= reqwest::get(url).await?;
    let content_type: Option<String>= response
    .headers()
    .get(reqwest::header::CONTENT_TYPE)
    .and_then(|header| header.to_str().ok())
    .map(str::to_owned);
    let status_code = response.status().as_u16();
    let final_address = response.url().to_string();
    let body= response.text().await?;
    Ok(FetchedPage {
        page_address: url.to_string(),
        status_code,
        content_type,
        final_address,
        body,
    })
}

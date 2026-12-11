pub struct FetchedPage {
    pub page_address: String,
    pub status_code: u16,
    pub content_type: Option<String>,
    pub final_address: String,
    pub body: String,
}

pub async fn load_text(url: &str) -> Result<FetchedPage, reqwest::Error> {
    let response= reqwest::get(url).await?;
    let body= response.text().await?;
    Ok(FetchedPage {
        page_address: url.to_string(),
        status_code: response.status().as_u16(),
        content_type: response.headers().get("content-type").to_str(),
        final_address: response.url().to_string(),
        body,
    })
}

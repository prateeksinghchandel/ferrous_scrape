pub struct CrawlTarget{
    pub url: String,
    pub depth: u32,
    pub parent_url: Option<String>,
}

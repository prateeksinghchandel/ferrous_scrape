mod crawler;

#[tokio::main]
async fn main() {
    let target_url= "https://example.com";
    crawler::queue::set_target(target_url.to_string(), 0, None);
    crawler::queue::start_crawling().await;
    // let fetch_result = crawler::fetcher::load_text("https://example.com").await;
    // crawler::parser::parse_result(&fetch_result.unwrap().body);
    
}
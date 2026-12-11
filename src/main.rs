mod crawler;

#[tokio::main]
async fn main() {

    let fetch_result = crawler::fetcher::load_text("https://example.com").await;
    println!("Fetched text: {:?}", fetch_result);
}
#[derive(Debug)]
pub struct CrawlTarget{
    pub url: String,
    pub depth: u32,
    pub parent_url: Option<String>,
}

let mut crawl_queue: Vec<CrawlTarget> = Vec::new();

pub fn set_target(url: String, depth: u32, parent_url: Option<String>){
    push_to_queue(entry(url, depth, parent_url));
}

fn entry(url:  String, depth: u32, parent_url:  Option<String>)-> CrawlTarget{
    CrawlTarget{
        url,
        depth,
        parent_url,
    }
}
fn push_to_queue(target: CrawlTarget){
    crawl_queue.push(target);
}

pub async fn start_crawling(){
    for target in crawl_queue {
        println!("Starting crawl for URL: {}", target.url);
    }
}
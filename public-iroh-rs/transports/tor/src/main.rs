#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    public_iroh::run(lafto_tor::bind, true).await
}

//! Child-process relay for R8b: prints "<relay url> <quic port>", then
//! serves until killed.

use std::io::Write;
use std::time::Duration;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let hello = pathweft_iroh_trial_relay_tests::start_relay().await;
    println!("{} {}", hello.url, hello.quic_port);
    let _ = std::io::stdout().flush();
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

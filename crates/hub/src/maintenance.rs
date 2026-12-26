//! Internal maintenance has the lifetime of the serving Hub, including during outages.

use std::time::Duration;

use aw_application::RuntimeReadiness;
use aw_persistence::{
    PostgresReadiness,
    task::{LeaseExpiryScan, TaskAdapter},
};
use tokio::time::{sleep, timeout};

// Keep the initial scan interval within 15 seconds, including the readiness
// probe. A slow tick cannot overlap the next one or cause a catch-up burst.
const TICK_BUDGET: Duration = Duration::from_secs(10);
const TICK_PAUSE: Duration = Duration::from_secs(5);

pub async fn run(datastore: PostgresReadiness, tasks: TaskAdapter) -> ! {
    let mut scan = LeaseExpiryScan::default();
    loop {
        let tick = async {
            if datastore.check().await.is_err() {
                eprintln!("aw-hub: lease maintenance datastore unavailable");
                return;
            }
            match tasks.expire_due_leases(&mut scan).await {
                Ok(0) => {}
                Ok(count) => eprintln!("aw-hub: lease maintenance expired={count}"),
                Err(_) => eprintln!("aw-hub: lease maintenance batch incomplete"),
            }
        };
        if timeout(TICK_BUDGET, tick).await.is_err() {
            eprintln!("aw-hub: lease maintenance tick timed out");
        }
        sleep(TICK_PAUSE).await;
    }
}

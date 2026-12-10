use std::time::Duration;

use teff_provider::pace::wait;
use tokio::time::{Instant, timeout};

#[tokio::test(start_paused = true)]
async fn requests_are_spaced_by_rpm() {
    timeout(Duration::from_secs(10), async {
        let start = Instant::now();
        wait("pace-spacing", Some(60)).await;
        let first = Instant::now();
        wait("pace-spacing", Some(60)).await;
        let second = Instant::now();
        wait("pace-spacing", Some(60)).await;
        let third = Instant::now();
        assert_eq!(first, start);
        assert!(second.duration_since(first) >= Duration::from_secs(1));
        assert!(third.duration_since(second) >= Duration::from_secs(1));
        assert!(start.elapsed() >= Duration::from_secs(2));

        assert!(
            timeout(Duration::from_millis(100), wait("pace-spacing", Some(60)),)
                .await
                .is_err()
        );
        wait("pace-spacing", Some(60)).await;
        assert_eq!(start.elapsed(), Duration::from_secs(3));

        let start = Instant::now();
        let request = || async {
            wait("pace-concurrent", Some(60)).await;
            Instant::now()
        };
        let (first, second, third) = tokio::join!(request(), request(), request());
        let mut starts = [first, second, third];
        starts.sort();
        assert_eq!(starts[0], start);
        assert!(starts[1].duration_since(starts[0]) >= Duration::from_secs(1));
        assert!(starts[2].duration_since(starts[1]) >= Duration::from_secs(1));
    })
    .await
    .expect("paced requests finish within the timeout");
}

#[tokio::test(start_paused = true)]
async fn providers_are_paced_separately() {
    timeout(Duration::from_secs(3), async {
        let start = Instant::now();
        wait("pace-separate-a", Some(60)).await;
        wait("pace-separate-b", Some(60)).await;
        assert_eq!(Instant::now(), start);
        tokio::join!(
            wait("pace-separate-a", Some(60)),
            wait("pace-separate-b", Some(60)),
        );
        assert_eq!(start.elapsed(), Duration::from_secs(1));
    })
    .await
    .expect("independent providers finish within the timeout");
}

#[tokio::test(start_paused = true)]
async fn no_rpm_means_no_wait() {
    timeout(Duration::from_secs(1), async {
        let start = Instant::now();
        wait("pace-disabled", Some(1)).await;
        for _ in 0..3 {
            wait("pace-disabled", None).await;
            wait("pace-disabled", Some(0)).await;
        }
        assert_eq!(Instant::now(), start);
    })
    .await
    .expect("disabled pacing returns without waiting");
}

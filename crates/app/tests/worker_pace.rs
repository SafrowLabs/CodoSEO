//! The pace a crawl starts from: on the cloud, a no-signup audit and a site nobody has verified
//! are fetched gently; a verified site, and anything self-hosted, at the default pace.

#[allow(dead_code)]
mod support;

use codoseo::worker::run::base_pace;
use codoseo_core::crawl::{AddressPolicy, Politeness};
use support::TestDb;

#[tokio::test]
async fn only_a_verified_site_gets_the_default_pace_on_the_cloud() {
    let db = TestDb::new().await;
    let site = db.seed_site("pace.test", "https://pace.test/").await;
    let cloud = AddressPolicy::Public;

    assert_eq!(
        base_pace(&db.pool, site, cloud, false).await,
        Politeness::unproven()
    );

    sqlx::query("UPDATE sites SET verified_at = now() WHERE id = $1")
        .bind(site)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        base_pace(&db.pool, site, cloud, false).await,
        Politeness::default()
    );
    // A no-signup audit is never verified, whatever the row says.
    assert_eq!(
        base_pace(&db.pool, site, cloud, true).await,
        Politeness::unproven()
    );
}

#[tokio::test]
async fn self_hosted_always_gets_the_default_pace() {
    let db = TestDb::new().await;
    let site = db.seed_site("pace.test", "https://pace.test/").await;
    for quick in [false, true] {
        assert_eq!(
            base_pace(&db.pool, site, AddressPolicy::AllowPrivate, quick).await,
            Politeness::default()
        );
    }
}

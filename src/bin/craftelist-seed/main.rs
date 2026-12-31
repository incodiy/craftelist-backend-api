mod bootstrap;
mod entitlements;
mod f1_f2;
mod f1_f2_helpers;
mod f3;
mod f3_extra_products;
mod f4;
mod f5;
mod f5_queue_couriers;
mod f6;
mod f7;
mod finance_gl;
mod hr;
mod hr_full;
mod product_studio;
mod reporting;
mod s3_seed_upload;
mod seed_config;
mod w15;
mod w15_6b;
mod w15_6c;

use std::process::ExitCode;

use sqlx::postgres::PgPoolOptions;

use crate::seed_config::{SeedConfig, SeedMode};

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("craftelist-seed failed: {err:?}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> craftelist_api::error::AppResult<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = SeedConfig::from_env_and_args(args)?;

    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&cfg.database_url)
        .await?;

    let superadmin_id = bootstrap::run_bootstrap(&pool, &cfg).await?;
    println!(
        "bootstrap complete: superadmin_email={} plans=4",
        cfg.superadmin_email
    );

    if cfg.mode == SeedMode::Dev {
        let demo_pw = cfg.demo_password.as_deref().unwrap_or("");
        let tctx = f1_f2::run_f1_f2(&pool, superadmin_id, demo_pw).await?;
        let f3_ctx = f3::run_f3(&pool, &tctx).await?;
        f3_extra_products::run_f3_extra_products(&pool, &tctx).await?;
        f4::run_f4(&pool, &tctx, &f3_ctx).await?;
        f5::run_f5(&pool, &tctx).await?;
        f6::run_f6(&pool, &tctx, demo_pw).await?;
        f7::run_f7(&pool, &tctx).await?;
        w15::run_w15_6a(&pool, &tctx).await?;
        w15_6b::run_w15_6b(&pool, &tctx).await?;
        w15_6c::run_w15_6c(&pool, &tctx).await?;
        hr::run_hr_lite_seed(&pool, &tctx).await?;
        finance_gl::run_finance_gl_seed(&pool, &tctx).await?;
        reporting::run_reporting_seed(&pool, &tctx).await?;
        product_studio::run_product_studio_seed(&pool, &tctx).await?;
        println!(
            "dev seed complete: tenants=[oven-ibu, roti-nusantara] items={} recipes={} po=3 batches=3 shifts=2 orders=8 cash_entries=8 opnames=2 transfers=1 capex=2 promos=3 notif_samples=4",
            f3_ctx.items.len(),
            f3_ctx.recipes.len()
        );
    }

    Ok(())
}

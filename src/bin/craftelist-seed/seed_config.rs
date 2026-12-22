use std::env;

use craftelist_api::error::{AppError, AppResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedMode {
    Bootstrap,
    Dev,
}

#[derive(Debug, Clone)]
pub struct SeedConfig {
    pub mode: SeedMode,
    pub database_url: String,
    pub app_env: String,
    pub allow_dev_seed: bool,
    pub superadmin_email: String,
    pub superadmin_password: String,
    pub demo_password: Option<String>,
}

impl SeedConfig {
    pub fn from_env_and_args(args: impl IntoIterator<Item = String>) -> AppResult<Self> {
        let mode = parse_mode_arg(args)?;
        let database_url = read_required_env("DATABASE_URL")?;
        let app_env = env::var("APP_ENV")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let allow_dev_seed = env::var("ALLOW_DEV_SEED")
            .map(|v| v.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let superadmin_email = read_required_env("SEED_SUPERADMIN_EMAIL")?.to_ascii_lowercase();
        let superadmin_password = read_required_env("SEED_SUPERADMIN_PASSWORD")?;
        let demo_password = env::var("SEED_DEMO_PASSWORD")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());

        let cfg = Self {
            mode,
            database_url,
            app_env,
            allow_dev_seed,
            superadmin_email,
            superadmin_password,
            demo_password,
        };
        cfg.validate_guard()?;
        Ok(cfg)
    }

    /// Strict fail-fast guard preventing dev/demo seeding in production environments.
    pub fn validate_guard(&self) -> AppResult<()> {
        if !self.superadmin_email.contains('@') {
            return Err(AppError::validation(
                "SEED_SUPERADMIN_EMAIL",
                "Email superadmin pada env tidak valid",
            ));
        }
        if self.superadmin_password.len() < 8 {
            return Err(AppError::validation(
                "SEED_SUPERADMIN_PASSWORD",
                "Password superadmin minimal 8 karakter",
            ));
        }
        if self.mode == SeedMode::Dev {
            if self.app_env.eq_ignore_ascii_case("production")
                || self.app_env.eq_ignore_ascii_case("prod")
            {
                return Err(AppError::Forbidden(
                    "SEEDER BLOCKED: --mode dev dilarang keras dijalankan saat APP_ENV=production"
                        .to_owned(),
                ));
            }
            if !self.allow_dev_seed {
                return Err(AppError::Forbidden(
                    "SEEDER BLOCKED: --mode dev memerlukan ALLOW_DEV_SEED=true".to_owned(),
                ));
            }
            let demo_pw = self.demo_password.as_deref().unwrap_or("");
            if demo_pw.len() < 8 {
                return Err(AppError::validation(
                    "SEED_DEMO_PASSWORD",
                    "SEED_DEMO_PASSWORD wajib diisi (minimal 8 karakter) untuk --mode dev",
                ));
            }
        }
        Ok(())
    }
}

fn parse_mode_arg(args: impl IntoIterator<Item = String>) -> AppResult<SeedMode> {
    let items: Vec<String> = args.into_iter().collect();
    let mut i = 0;
    while i < items.len() {
        if items[i] == "--mode" {
            let val = items.get(i + 1).map(String::as_str).unwrap_or("");
            return match val {
                "bootstrap" => Ok(SeedMode::Bootstrap),
                "dev" => Ok(SeedMode::Dev),
                other => Err(AppError::validation(
                    "mode",
                    format!("Mode seeder tidak valid: '{other}' (gunakan bootstrap atau dev)"),
                )),
            };
        }
        if let Some(val) = items[i].strip_prefix("--mode=") {
            return match val {
                "bootstrap" => Ok(SeedMode::Bootstrap),
                "dev" => Ok(SeedMode::Dev),
                other => Err(AppError::validation(
                    "mode",
                    format!("Mode seeder tidak valid: '{other}' (gunakan bootstrap atau dev)"),
                )),
            };
        }
        i += 1;
    }
    Err(AppError::validation(
        "mode",
        "Argumen wajib: --mode bootstrap atau --mode dev",
    ))
}

fn read_required_env(key: &str) -> AppResult<String> {
    let val = env::var(key).unwrap_or_default().trim().to_owned();
    if val.is_empty() {
        return Err(AppError::validation(
            key,
            format!("Environment variable wajib belum diisi: {key}"),
        ));
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cfg(
        mode: SeedMode,
        app_env: &str,
        allow_dev: bool,
        demo_pw: Option<&str>,
    ) -> SeedConfig {
        SeedConfig {
            mode,
            database_url: "postgres://user:pass@localhost:5432/db".to_owned(),
            app_env: app_env.to_owned(),
            allow_dev_seed: allow_dev,
            superadmin_email: "admin@craftelist.test".to_owned(),
            superadmin_password: "strong-test-password-123".to_owned(),
            demo_password: demo_pw.map(str::to_owned),
        }
    }

    #[test]
    fn guard_blocks_dev_mode_in_production() {
        let cfg = sample_cfg(SeedMode::Dev, "production", true, Some("demo-pass-123"));
        assert!(cfg.validate_guard().is_err());
        let cfg_short = sample_cfg(SeedMode::Dev, "prod", true, Some("demo-pass-123"));
        assert!(cfg_short.validate_guard().is_err());
    }

    #[test]
    fn guard_blocks_dev_mode_without_allow_flag() {
        let cfg = sample_cfg(SeedMode::Dev, "development", false, Some("demo-pass-123"));
        assert!(cfg.validate_guard().is_err());
    }

    #[test]
    fn guard_requires_demo_password_for_dev_mode() {
        let cfg = sample_cfg(SeedMode::Dev, "development", true, None);
        assert!(cfg.validate_guard().is_err());
    }

    #[test]
    fn guard_allows_dev_mode_when_explicitly_enabled() {
        let cfg = sample_cfg(SeedMode::Dev, "development", true, Some("demo-pass-123"));
        assert!(cfg.validate_guard().is_ok());
    }

    #[test]
    fn guard_allows_bootstrap_in_production() {
        let cfg = sample_cfg(SeedMode::Bootstrap, "production", false, None);
        assert!(cfg.validate_guard().is_ok());
    }
}

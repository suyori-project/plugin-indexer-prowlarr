use crate::{ProwlarrPlugin, normalize_base_url};
use serde::Deserialize;
use suyori_contracts::buffa_types::google::protobuf::{Struct, value};
use suyori_contracts::suyori::plugin::v1::PluginManifest;
use suyori_plugin_sdk::{ConfigValidation, HealthReport, PluginLifecycle};

#[derive(Deserialize)]
struct HealthIssue {
    #[serde(rename = "type")]
    issue_type: String,
}

impl PluginLifecycle for ProwlarrPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.inner.manifest
    }

    async fn health_check(&self) -> HealthReport {
        let base_url = match &self.inner.base_url {
            Ok(url) => url,
            Err(err) => return HealthReport::unhealthy(err.clone()),
        };

        let Ok(url) = base_url.join("api/v1/health") else {
            return HealthReport::unhealthy("Invalid health endpoint");
        };
        let issues = match self.json::<Vec<HealthIssue>>(url).await {
            Ok(issues) => issues,
            Err(error) => {
                return HealthReport::unhealthy(
                    error
                        .message
                        .unwrap_or_else(|| "Prowlarr health check failed".into()),
                );
            }
        };

        let mut error_count = 0usize;
        let mut warning_count = 0usize;

        for issue in &issues {
            let kind = issue.issue_type.trim().to_ascii_lowercase();
            match kind.as_str() {
                "error" => {
                    error_count += 1;
                }
                "warning" => {
                    warning_count += 1;
                }
                _ => {}
            }
        }

        if error_count > 0 || warning_count > 0 {
            HealthReport::degraded("Prowlarr reported upstream health issues")
        } else {
            HealthReport::healthy("Prowlarr reachable and healthy")
        }
        .with_detail("issue_count", issues.len().to_string())
        .with_detail("error_count", error_count.to_string())
        .with_detail("warning_count", warning_count.to_string())
    }

    async fn validate_config(&self, config: Option<&Struct>) -> ConfigValidation {
        let mut validation = ConfigValidation::ok();

        if let Err(err) = &self.inner.base_url {
            validation = validation.with_error(format!("runtime base_url invalid: {err}"));
        }

        let Some(cfg) = config else {
            return validation;
        };

        if let Some(val) = cfg.fields.get("base_url") {
            match &val.kind {
                Some(value::Kind::StringValue(raw)) => {
                    if let Err(err) = normalize_base_url(raw) {
                        validation = validation.with_error(err);
                    }
                }
                _ => {
                    validation = validation.with_error("base_url must be a string");
                }
            }
        }

        if let Some(val) = cfg.fields.get("timeout_ms") {
            match &val.kind {
                Some(value::Kind::NumberValue(ms)) if *ms > 0.0 && *ms <= 120_000.0 => {}
                _ => {
                    validation =
                        validation.with_error("timeout_ms must be a number between 1 and 120000");
                }
            }
        }

        if cfg.fields.contains_key("api_key") {
            validation = validation.with_error(
                "api_key must be supplied via secret_files instead of inline YAML config",
            );
        }

        validation
    }
}

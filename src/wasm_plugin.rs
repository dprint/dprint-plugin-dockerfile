use dprint_core::configuration::ConfigKeyMap;
use dprint_core::configuration::GlobalConfiguration;
use dprint_core::generate_plugin_code;
use dprint_core::plugins::CheckConfigUpdatesMessage;
use dprint_core::plugins::ConfigChange;
use dprint_core::plugins::FileEncoding;
use dprint_core::plugins::FileMatchingInfo;
use dprint_core::plugins::FormatError;
use dprint_core::plugins::FormatResult;
use dprint_core::plugins::PluginInfo;
use dprint_core::plugins::PluginResolveConfigurationResult;
use dprint_core::plugins::SyncFormatRequest;
use dprint_core::plugins::SyncHostFormatRequest;
use dprint_core::plugins::SyncPluginHandler;
use dprint_core::plugins::decode_file_bytes;

use super::configuration::Configuration;
use super::configuration::resolve_config;

struct DockerfilePluginHandler;

impl SyncPluginHandler<Configuration> for DockerfilePluginHandler {
  fn resolve_config(&mut self, config: ConfigKeyMap, global_config: &GlobalConfiguration) -> PluginResolveConfigurationResult<Configuration> {
    let result = resolve_config(config, global_config);
    PluginResolveConfigurationResult {
      config: result.config,
      diagnostics: result.diagnostics,
      file_matching: FileMatchingInfo {
        // the cli matches extensions case sensitively, so include the common `*.Dockerfile` casing,
        // and Containerfiles (Podman and Buildah) use the same syntax
        file_extensions: vec![
          "dockerfile".to_string(),
          "Dockerfile".to_string(),
          "containerfile".to_string(),
          "Containerfile".to_string(),
        ],
        file_names: vec!["Dockerfile".to_string(), "Containerfile".to_string()],
        additive: false,
      },
    }
  }

  fn plugin_info(&mut self) -> PluginInfo {
    let version = env!("CARGO_PKG_VERSION").to_string();
    PluginInfo {
      name: env!("CARGO_PKG_NAME").to_string(),
      version: version.clone(),
      config_key: "dockerfile".to_string(),
      help_url: "https://dprint.dev/plugins/dockerfile".to_string(),
      config_schema_url: format!("https://plugins.dprint.dev/dprint/dprint-plugin-dockerfile/{}/schema.json", version),
      update_url: Some("https://plugins.dprint.dev/dprint/dprint-plugin-dockerfile/latest.json".to_string()),
      supports_range_formatting: true,
      skip_stable_format: false,
    }
  }

  fn check_config_updates(&self, _message: CheckConfigUpdatesMessage) -> Result<Vec<ConfigChange>, FormatError> {
    Ok(Vec::new())
  }

  fn license_text(&mut self) -> String {
    std::str::from_utf8(include_bytes!("../LICENSE")).unwrap().into()
  }

  fn format(&mut self, request: SyncFormatRequest<Configuration>, _format_with_host: impl FnMut(SyncHostFormatRequest) -> FormatResult) -> FormatResult {
    let (file_text, encoding) = decode_file_bytes(request.file_bytes)?;
    let range = request.range.map(|range| encoding.text_range(&file_text, range));
    // formatting the whole file removes a UTF-8 byte order mark, but formatting a range
    // only changes the range
    let removes_utf8_bom = range.is_none() && encoding == FileEncoding::Utf8Bom;
    let result = match range {
      Some(range) => crate::format_range::format_text_range(request.file_path, &file_text, range, request.config, request.arena_pool),
      None => crate::format_text::format_text(request.file_path, &file_text, request.config, request.arena_pool),
    }
    .map_err(FormatError::new)?;
    if removes_utf8_bom {
      // the file changes even when the text is already formatted, since the mark is removed
      return Ok(Some(FileEncoding::Utf8.encode(result.unwrap_or(file_text))));
    }
    Ok(result.map(|file_text| encoding.encode(file_text)))
  }
}

generate_plugin_code!(DockerfilePluginHandler, DockerfilePluginHandler);

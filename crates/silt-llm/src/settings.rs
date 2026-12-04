//! How a model is run: its KV cache's type, the sampling its makers
//! publish, and where llama.cpp's `--fit` places it, as `llama-fit-params`
//! reports before it loads (ADR 0092, ADR 0166).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The KV cache's type. q8_0 takes about half f16's memory, for little loss.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KvCache {
    #[default]
    Q8_0,
    F16,
}

impl KvCache {
    /// llama.cpp's flags for it. A quantized V cache needs flash attention,
    /// which `-fa auto`, the default, turns on for it.
    pub fn args(self) -> Vec<String> {
        match self {
            Self::Q8_0 => ["--cache-type-k", "q8_0", "--cache-type-v", "q8_0"].map(str::to_owned).to_vec(),
            Self::F16 => Vec::new(),
        }
    }

    /// An f16 cache's bytes per token, in this type: q8_0 keeps 34 bytes
    /// per 32 values where f16 keeps 64.
    pub fn bytes(self, f16: u64) -> u64 {
        match self {
            Self::Q8_0 => f16.saturating_mul(17).div_ceil(32),
            Self::F16 => f16,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "q8_0" => Some(Self::Q8_0),
            "f16" => Some(Self::F16),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Q8_0 => "q8_0",
            Self::F16 => "f16",
        }
    }
}

/// Sampling a model starts with; a request's own values win. What's unset
/// is llama-server's default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Sampling {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_p: Option<f64>,
}

impl Sampling {
    /// What a model's `generation_config.json` says to sample with.
    pub fn from_generation_config(config: &Value) -> Self {
        let unit = |key: &str| config[key].as_f64().filter(|value| (0.0..=1.0).contains(value));
        Self {
            temperature: config["temperature"].as_f64().filter(|value| (0.0..=5.0).contains(value)),
            top_p: unit("top_p"),
            top_k: config["top_k"].as_u64().and_then(|top_k| u32::try_from(top_k).ok()),
            min_p: unit("min_p"),
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(temperature) = self.temperature {
            args.extend(["--temp".to_owned(), temperature.to_string()]);
        }
        if let Some(top_p) = self.top_p {
            args.extend(["--top-p".to_owned(), top_p.to_string()]);
        }
        if let Some(top_k) = self.top_k {
            args.extend(["--top-k".to_owned(), top_k.to_string()]);
        }
        if let Some(min_p) = self.min_p {
            args.extend(["--min-p".to_owned(), min_p.to_string()]);
        }
        args
    }
}

/// Where a model's weights go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    Gpu,
    /// Some layers, or a mixture of experts' experts, on the CPU: it runs,
    /// more slowly.
    GpuAndCpu,
    Cpu,
}

/// What `llama-fit-params` chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fitted {
    pub context: u32,
    pub gpu_layers: u32,
    /// Tensors it put elsewhere than the GPU, as `-ot` patterns.
    pub overrides: Vec<String>,
}

impl Fitted {
    /// Where it put the weights, for a model of `layers` layers where
    /// that's known.
    pub fn placement(&self, layers: Option<u64>) -> Placement {
        let on_cpu = |pattern: &String| pattern.rsplit_once('=').is_some_and(|(_, buffer)| buffer.starts_with("CPU"));
        let all_layers = layers.is_none_or(|layers| u64::from(self.gpu_layers) >= layers);
        if self.gpu_layers == 0 {
            Placement::Cpu
        } else if all_layers && !self.overrides.iter().any(on_cpu) {
            Placement::Gpu
        } else {
            Placement::GpuAndCpu
        }
    }
}

/// Reads what `llama-fit-params` prints on stdout: one line of llama.cpp
/// flags, `-c 32768 -ngl 49[ -ts 20,29][ -ot "pattern=CPU,…"]`.
pub fn parse_fitted(output: &str) -> Option<Fitted> {
    let line = output.lines().map(str::trim).find(|line| line.starts_with("-c "))?;
    let mut words = line.split_whitespace();
    let mut context = None;
    let mut gpu_layers = None;
    let mut overrides = Vec::new();
    while let Some(word) = words.next() {
        match word {
            "-c" => context = words.next().and_then(|value| value.parse().ok()),
            "-ngl" => gpu_layers = words.next().and_then(|value| value.parse::<i64>().ok()),
            "-ot" => {
                let value = words.next().unwrap_or_default().trim_matches('"');
                overrides.extend(value.split(',').filter(|pattern| !pattern.is_empty()).map(str::to_owned));
            }
            _ => {}
        }
    }
    Some(Fitted { context: context?, gpu_layers: u32::try_from(gpu_layers?.max(0)).unwrap_or(u32::MAX), overrides })
}

/// `$SILT_LLAMA_FIT_PARAMS` if set, else the `llama-fit-params` beside
/// `server`, as llama.cpp's builds ship them.
pub fn find_fit_params(chosen: Option<OsString>, server: &Path, is_file: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    if let Some(chosen) = chosen.filter(|chosen| !chosen.is_empty()) {
        let chosen = PathBuf::from(chosen);
        return is_file(&chosen).then_some(chosen);
    }
    let beside = server.parent()?.join(format!("llama-fit-params{}", std::env::consts::EXE_SUFFIX));
    is_file(&beside).then_some(beside)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn fit_params_line_is_read() {
        let output = "-c 65536 -ngl 41 -ts 20,21 -ot \"blk\\.30\\.ffn_(up|down|gate)_(ch|)exps=CPU,blk\\.31\\.ffn_(up|down|gate)_(ch|)exps=CPU\"\n";
        let fitted = parse_fitted(output).expect("read");
        assert_eq!(fitted.context, 65_536);
        assert_eq!(fitted.gpu_layers, 41);
        assert_eq!(fitted.overrides.len(), 2);
        assert_eq!(fitted.placement(Some(40)), Placement::GpuAndCpu, "experts on the CPU");
        let whole = parse_fitted("-c 32768 -ngl 49").expect("read");
        assert!(whole.overrides.is_empty());
        assert_eq!(whole.placement(Some(48)), Placement::Gpu);
        assert_eq!(whole.placement(Some(60)), Placement::GpuAndCpu, "layers left on the CPU");
        assert_eq!(parse_fitted("-c 8192 -ngl 0").expect("read").placement(None), Placement::Cpu);
        assert_eq!(parse_fitted("main: failed to fit CLI arguments to free memory, exiting..."), None);
    }

    #[test]
    fn fit_params_is_found_beside_the_server_unless_chosen() {
        let suffix = std::env::consts::EXE_SUFFIX;
        let server = Path::new("/opt/llama").join(format!("llama-server{suffix}"));
        let beside = Path::new("/opt/llama").join(format!("llama-fit-params{suffix}"));
        assert_eq!(find_fit_params(None, &server, |path| path == beside), Some(beside.clone()));
        assert_eq!(find_fit_params(None, &server, |_| false), None);
        assert_eq!(find_fit_params(Some("/x/fit".into()), &server, |path| path == Path::new("/x/fit")), Some("/x/fit".into()));
    }

    #[test]
    fn sampling_comes_from_generation_config() {
        let qwen = json!({"do_sample": true, "temperature": 0.6, "top_k": 20, "top_p": 0.95, "eos_token_id": [1, 2]});
        let sampling = Sampling::from_generation_config(&qwen);
        assert_eq!(sampling, Sampling { temperature: Some(0.6), top_p: Some(0.95), top_k: Some(20), min_p: None });
        assert_eq!(sampling.args().join(" "), "--temp 0.6 --top-p 0.95 --top-k 20");
        assert!(Sampling::from_generation_config(&json!({"top_p": 7})).is_empty(), "nonsense is left out");
    }

    #[test]
    fn a_q8_cache_takes_about_half() {
        assert_eq!(KvCache::Q8_0.bytes(64), 34);
        assert_eq!(KvCache::F16.bytes(64), 64);
        assert_eq!(KvCache::default().args().join(" "), "--cache-type-k q8_0 --cache-type-v q8_0");
        assert_eq!(KvCache::parse("f16"), Some(KvCache::F16));
    }
}

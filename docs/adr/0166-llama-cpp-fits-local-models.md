# 0166: llama.cpp fits local models to the memory free

- Status: accepted
- Date: 2026-12-04
- Amends: [ADR 0092](0092-local-models.md) (how a model's context is sized and how `llama-server` is started)

## Context
ADR 0092 sized a model's context from its GGUF header: KV bytes per token as layers × KV heads × (key + value) × 2, as f16, against the devices' total memory. `llama-server` then started with `-ngl 999 -c <that context>`.

That went wrong in three ways (`docs/research/local-harnesses.md`, [#560](https://github.com/Urcra/silt/issues/560)):
- **Current architectures need far less KV than the estimate.** Hybrid models (Qwen 3.5 and 3.6, Qwen3-Next) have about a quarter full-attention layers, sliding-window layers (Gemma, gpt-oss) keep a window, and MLA (DeepSeek) compresses. The estimate counts every layer as full attention, so these models started with a fraction of the context they had room for.
- **Mixture-of-experts models larger than the GPU were "too big".** They run with their experts on the CPU, but `-ngl 999` keeps every layer on the GPU.
- **Total memory isn't free memory.** A desktop and a browser hold some of it.

llama.cpp solved this itself. `--fit`, on by default, fits whatever isn't set to the devices' free memory at load time: it shrinks the context down to `--fit-ctx`, and moves layers or experts to the CPU. Setting `-ngl` or `-c` turns those parts of it off. `llama-fit-params`, which ships beside `llama-server`, prints what `--fit` would choose without loading the weights: one line of flags, `-c <context> -ngl <layers>[ -ts …][ -ot "<pattern>=CPU,…"]`, and an exit code of 1 with "failed to fit" when nothing does. It reads only metadata and takes a second or so.

## Decision
**llama.cpp places the model and sizes its context.**
- `llama-server` starts without `-ngl`, and with `-c` only when the person chose a context (`silt model set <model> --context <tokens>`; `auto` goes back to llama.cpp's choice).
- It starts with `--fit-ctx 8192`, so `--fit` never shrinks the context below what an agent's system prompt and tools need.

**`llama-fit-params` says how a model fits before it loads.** Silt runs it with the same model flags when a model is pulled and when its settings change. From its answer, Silt keeps with the model:
- the context it gets, which Claude Code's `CLAUDE_CODE_AUTO_COMPACT_WINDOW` and the `local` agent's compaction go by;
- whether it fits: it fits when fit-params placed it, tightly when it had to go below 8k of context, and not when fit-params found no way;
- where it runs: on the GPU, partly on the CPU (layers or experts moved there, so more slowly), or on the CPU.

**The context it really got wins.** `--fit` decides at load from what's free then, which may differ from what fit-params saw. After a load the gateway reads the context from `/props` and keeps it with the model.

**Silt's own estimate stays as the fallback,** for a `llama-server` without `llama-fit-params` beside it (`SILT_LLAMA_FIT_PARAMS` names another), for one that fails, and for a quantization not downloaded yet, whose header isn't here to read. It now uses free memory, and the KV cache's type.

**The KV cache is q8_0 by default** ([#561](https://github.com/Urcra/silt/issues/561)): `--cache-type-k q8_0 --cache-type-v q8_0`, about half f16's memory for little loss, as ADR 0092's hardware table assumed. A quantized V cache needs flash attention, which llama.cpp's default `-fa auto` turns on for it. `silt model set <model> --kv-cache f16` turns it off for a model that does worse with it. fit-params is given the same flags, so the context it reports is for the cache the model runs with.

**Sampling comes from the model's makers** ([#563](https://github.com/Urcra/silt/issues/563)). At pull, Silt reads `generation_config.json` from the repository a GGUF's card names as `base_model`, else from the GGUF's own, and keeps its temperature, top-p, top-k and min-p with the model. They're passed as `--temp`, `--top-p`, `--top-k` and `--min-p`, so they apply to `local` and Claude Code alike, and a request's own values still win. Still no catalog in the binary: the values come from the model's own files. `silt model set` changes them, and `default` leaves one to llama-server.

## Consequences
- Hybrid, sliding-window and MLA models get the context llama.cpp computes for them, and MoE models larger than the GPU run with their experts on the CPU instead of being refused. The person sees that they run partly on the CPU, as they're slower.
- The context a model will get isn't known exactly until it loads, and can differ between loads as free memory changes. Silt keeps the last one; the `local` agent also checks each request's size and makes room when `llama-server` refuses one as too long ([#558](https://github.com/Urcra/silt/issues/558)).
- Contexts can be larger than ADR 0092's 131k cap, when the model was trained for more and the memory is free.
- Settings › Local models doesn't show where a model runs, or edit sampling and the KV cache, yet; the CLI does, and the API views carry them.

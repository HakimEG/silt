# 0168: Dictation through ElevenLabs Scribe

- Status: proposed
- Date: 2026-12-07
- Amends: [ADR 0061](0061-dictation-on-this-machine.md) (a cloud service, chosen per machine, beside the local model), [ADR 0079](0079-voice-in-a-page.md) (where `dictation` is offered)
- Builds on: [ADR 0093](0093-silt-sandboxes-the-agents-it-starts.md) (secrets in the keyring), [ADR 0134](0134-no-telemetry-and-an-offline-switch.md) (Offline)

## Context
Dictation runs on this machine's streaming model (ADR 0061). It's English only (#193), less accurate than a large model, and needs `silt-voice` and an 80 MB model. ADR 0061 rejected a cloud service because it sends audio off the machine and needs an account. Both are true, and some people accept them for better words in more languages.

ElevenLabs' Scribe has a realtime WebSocket API: 16 kHz PCM in, partial and committed transcripts out, with punctuation, in some 90 languages, detected or chosen. It's paid per hour of audio sent, on the person's own ElevenLabs account. A server can mint a single-use token, so a browser can connect without holding the key.

## Decision
**A second engine, chosen per machine, off by default.**
- **Settings › Dictation** (the daemon's UI only) holds:
  - **Engine:** Local (default) or ElevenLabs Scribe.
  - **Key:** the person's ElevenLabs API key.
  - **Language:** Detect, or one language. Scribe only; Local stays English.
- The engine and language are kept in `$SILT_HOME/voice.json`. The key is kept in the system's keyring, as `voice:elevenlabs`, as credentials are (ADR 0093). It's never written to a file, sent to a browser or synced.
- **Saving a key checks it** by minting a token. The page then says whether ElevenLabs took it, refused it, or couldn't be reached.
- **The model is `scribe_v3_live`.** ElevenLabs recommends it for realtime. It's set in one place in the daemon, not offered as a setting.

**The browser talks to Scribe. The key stays with the daemon.**
- `POST /api/voice/token` reads the key and asks ElevenLabs for a single-use `realtime_scribe` token, lasting at most the take's five minutes (`max_session_duration_seconds`). It answers with the whole WebSocket URL to open: the token, `model_id`, `audio_format=pcm_16000`, `commit_strategy=vad` and the language, if one is chosen. The daemon builds the URL, so the model and parameters live in one place. `SILT_ELEVENLABS_URL` points it elsewhere for tests.
- Each take mints a fresh token. A token works once and lapses in 15 minutes, so a leaked one is of little use.
- The browser streams the microphone straight to that URL. The daemon never sees the audio. It holds no second socket for the take.
- This route is beside ADR 0061's voice routes, and like them isn't a socket `Request`.
- **Why not have the daemon proxy the audio:** with the token, a take needs nothing from the daemon once it starts. The same transport then serves the hosted app and phones once a server can mint tokens (#195).

**Same take, another transport.**
- `voice.ts` keeps everything around a take: the microphone, the levels, the preview, keep, discard, ⏎, Ctrl+M and the five-minute limit. Only the transport differs.
- The Scribe transport sends each 100 ms frame as an `input_audio_chunk` message: the frame as 16-bit little-endian PCM, in base64. It maps Scribe's messages onto ADR 0061's events:
  - `partial_transcript` is a `partial`;
  - `committed_transcript` is a `segment`;
  - finishing sends an empty chunk with `commit: true`, and the commit that answers it is `done`;
  - an error message is `failed`, said in Silt's words, such as "ElevenLabs refused the key" or "Your ElevenLabs quota is used up".
- `commit_strategy=vad` commits each phrase after a pause, so the preview settles as the person talks.

**Who sees it, and what they're told.**
- `GET /api/voice` says which engine is chosen and whether it's ready: for Local, the helper and model are there; for Scribe, a key is kept. The microphone shows when the chosen engine is ready, so a machine without `silt-voice` can dictate with Scribe.
- **What the microphone says:** its tooltip says where the voice goes, "stays on this machine" or "goes to ElevenLabs". While a take runs, the bar under the box names ElevenLabs.
- **Scribe chosen without a key:** the first press offers to open Settings › Dictation rather than downloading a model.
- **In a page:** ADR 0079's `dictation` follows the chosen engine. A page's take with Scribe goes to ElevenLabs too, and the consent prompt says so.
- **Offline** (ADR 0134) stops Scribe. Someone who turns Offline on expects their voice to stay put, though a take is something they ask for each time. The microphone says dictation through ElevenLabs is off while offline, and Settings › Dictation says why. Local takes go on.

## Consequences
- **Better words, in more languages,** for people who choose to send their voice to ElevenLabs. Local stays the default, and nothing changes for those who don't choose Scribe.
- **The audio leaves the machine,** to ElevenLabs, under the person's account and ElevenLabs' terms. ElevenLabs keeps logs unless the account has zero retention, which is an enterprise feature. The settings page says so before a key is added.
- **It needs a network,** and fails with a note under the box when there's none. The daemon reaches `api.elevenlabs.io` only to mint tokens, and the browser only to dictate. The network guide lists both.
- **It costs money** per hour of audio, silence included, billed by ElevenLabs. Silt shows no usage.
- `silt_proto::view` and `PROTOCOL` are unchanged. The hosted app and phones still don't dictate; #195 can build on the token route.
- **Testing:** a fake Scribe in `silt-fake-agent` and `SILT_ELEVENLABS_URL` let the end-to-end tests run takes without a network or a key.

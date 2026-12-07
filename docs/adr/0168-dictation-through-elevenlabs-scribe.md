# 0168: Dictation through ElevenLabs Scribe

- Status: accepted
- Date: 2026-12-07
- Amends: [ADR 0061](0061-dictation-on-this-machine.md) (a cloud service beside the local model), [ADR 0065](0065-workspaces.md) (a workspace's dictation, and a rule for it), [ADR 0079](0079-voice-in-a-page.md) (where `dictation` is offered), [ADR 0092](0092-local-models.md) (Local only keeps dictation on the machine)
- Builds on: [ADR 0093](0093-silt-sandboxes-the-agents-it-starts.md) (secrets in the keyring), [ADR 0134](0134-no-telemetry-and-an-offline-switch.md) (Offline)

## Context
Dictation runs on this machine's streaming model (ADR 0061). It's English only (#193), less accurate than a large model, and needs `silt-voice` and an 80 MB model. ADR 0061 rejected a cloud service because it sends audio off the machine and needs an account. Both are true, and some people accept them for better words in more languages.

Whether a voice may go to a processor is often not the person's call alone. An employer without a data processing agreement with ElevenLabs can't let work be dictated through it, while the same person may happily use it for their own projects. Workspaces (ADR 0065) already draw that line, with rules an org can set.

ElevenLabs' Scribe has a realtime WebSocket API: 16 kHz PCM in, partial and committed transcripts out, with punctuation, in some 90 languages, detected or chosen. It's paid per hour of audio sent, on the person's own ElevenLabs account. A server can mint a single-use token, so a browser can connect without holding the key.

## Decision
**A second engine, off by default, chosen for the machine and per workspace.**
- **Settings › Dictation** (the daemon's UI only) holds this machine's choices, which every workspace takes unless it sets its own:
  - **Engine:** On this machine (the default) or ElevenLabs Scribe.
  - **Key:** the person's ElevenLabs API key.
  - **Language:** Detect, or one language. Scribe only; the local model stays English.
  - It also lists the workspaces that choose otherwise, or whose rules refuse an engine.
- **A workspace's Dictation**, in Settings › Workspaces, beside its defaults:
  - **Engine:** This machine's (the default), On this machine, or ElevenLabs Scribe.
  - **Key:** This machine's, or its own. Work can then dictate through the company's ElevenLabs account, the one with the agreement, while Personal uses the person's.
  - It's kept in the workspace's record in `workspaces.json`, as `dictation: {engine, own_key}`. It's a choice, not a rule: it only says what a take there uses.
- The machine's engine and language are kept in `$SILT_HOME/voice.json`. Keys are kept in the system's keyring, as credentials are (ADR 0093): the machine's as `voice:elevenlabs`, a workspace's own as `voice:elevenlabs:<workspace>`. They're never written to a file, sent to a browser or synced.
- **Saving a key checks it** by minting a token. The page then says whether ElevenLabs took it, refused it, or couldn't be reached.
- **The model is `scribe_v3_live`.** ElevenLabs recommends it for realtime. It's set in one place in the daemon, not offered as a setting.

**A rule says which engines a workspace allows,** as `Policy.dictation`, a set of `local` and `elevenlabs`, any when unset.
- An org's policy can set it too, and the stricter applies, as for every rule (ADR 0065): the sets intersect. An org without an agreement with ElevenLabs sets `local`, and no member's machine sends its projects' voices there.
- **Local only** (ADR 0092) allows `local` alone, whatever else is set.
- **A refused engine refuses the take.** Silt doesn't fall back to the other engine, which would quietly change where the voice goes or how well it's heard. The press says which rule refuses it and where the rule came from: "Work's rules refuse ElevenLabs: acme's policy on silt.acme.dev". The workspace's settings say the same where its engine is refused.
- **The daemon enforces it.** A take names its workspace, and the daemon answers only what the rules allow. The local socket refuses a take whose workspace refuses `local`. The token route mints no token for one that refuses `elevenlabs`, and without a token the browser can't reach Scribe.
- Set with `silt workspace policy <workspace> --dictation local,elevenlabs|any` and `silt org policy <org> --dictation …`, and in Settings › Workspaces' rules and Settings › Orgs' policy.

**The browser talks to Scribe. The key stays with the daemon.**
- `POST /api/voice/token`, given the take's workspace, checks that its rules allow Scribe, reads the key it uses, and asks ElevenLabs for a single-use `realtime_scribe` token, lasting at most the take's five minutes (`max_session_duration_seconds`). It answers with the whole WebSocket URL to open: the token, `model_id`, `audio_format=pcm_16000`, `commit_strategy=vad` and the language, if one is chosen. The daemon builds the URL, so the model and parameters live in one place. `SILT_ELEVENLABS_URL` points it elsewhere for tests.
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
- **Which workspace a take is in:** a thread's, a chat's, a new thread's project's, or for a page, its thread's.
- `GET /api/voice?workspace=` says which engine applies there and whether it's ready: for the local model, the helper and model are there; for Scribe, a key is kept. Where the rules refuse that engine, it says which rule and where from. The microphone shows wherever an engine is chosen, so a machine without `silt-voice` can dictate with Scribe.
- **What the microphone says:** its tooltip says where the voice goes, "stays on this machine" or "goes to ElevenLabs". While a take runs, the bar under the box names ElevenLabs.
- **Scribe chosen without a key:** the first press offers to open Settings › Dictation rather than downloading a model.
- **In a page:** ADR 0079's `dictation` follows the chosen engine. A page's take with Scribe goes to ElevenLabs too, and the consent prompt says so.
- **Offline** (ADR 0134) stops Scribe. Someone who turns Offline on expects their voice to stay put, though a take is something they ask for each time. The microphone says dictation through ElevenLabs is off while offline, and Settings › Dictation says why. Local takes go on.

## Consequences
- **Better words, in more languages,** for people who choose to send their voice to ElevenLabs. Local stays the default, and nothing changes for those who don't choose Scribe.
- **An org decides where its projects' voices may go,** and a person can keep work and their own projects apart with a workspace's engine and key.
- `Policy` gains an optional field. An org's policy saved with it is read by machines that don't know it as before; they have no Scribe to refuse.
- **The audio leaves the machine,** to ElevenLabs, under the person's account and ElevenLabs' terms. ElevenLabs keeps logs unless the account has zero retention, which is an enterprise feature. The settings page says so before a key is added.
- **It needs a network,** and fails with a note under the box when there's none. The daemon reaches `api.elevenlabs.io` only to mint tokens, and the browser only to dictate. The network guide lists both.
- **It costs money** per hour of audio, silence included, billed by ElevenLabs. Silt shows no usage.
- `silt_proto::view` and `PROTOCOL` are unchanged. The hosted app and phones still don't dictate; #195 can build on the token route.
- **Testing:** `SILT_ELEVENLABS_URL` points the daemon at a stand-in for ElevenLabs' token endpoint, and the end-to-end tests route Scribe's WebSocket in the browser, so takes run without a network or an account. `SILT_ELEVENLABS_KEY` gives the machine's key where there's no keyring, as on CI and headless machines.

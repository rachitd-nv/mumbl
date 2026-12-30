# Mumbl user guide

## Install or upgrade

If you built the Debian package locally, install the version from the project directory.

```bash
version=$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml)
sudo apt install "./target/package/mumbl_${version}_amd64.deb"
```

The Debian package stores speech models separately in your user account. To install the default Parakeet Unified English model, run the following command.

```bash
mumblctl install-model
```

This also downloads the small Silero voice activity model (under 1 MB). It trims silence before recognition, speeds up short dictations, and stops silent recordings from producing phantom words. If that download fails, the speech model still works. Run `mumblctl install-model silero-vad` and restart Mumbl to add silence detection.

New profiles start with Parakeet Unified English. Upgrading preserves your saved model and language. For multilingual dictation, open **Settings → Dictation → Speech model**, choose **Whisper Turbo Q5**, then choose a language or leave detection on **Automatic**. The **In use** label marks your current model.

| Model | Download | Best for | CLI name |
| --- | --- | --- | --- |
| Parakeet Unified | 731 MB | Fast English dictation with punctuation (default) | `parakeet` |
| Whisper Turbo Q5 | 574 MB | Everyday multilingual dictation | `large-v3-turbo-q5_0` |
| Whisper Turbo | 1.6 GB | Shorter waits on a GPU | `large-v3-turbo` |
| Whisper Large v3 | 3.1 GB | Accuracy when a longer wait is acceptable | `large-v3` |

Open **7 more models** for the other option, the multilingual Parakeet models below, and the English-only Whisper models Tiny (`tiny.en`, 75 MB), Base (`base.en`, 142 MB), Small (`small.en`, 466 MB) and Medium (`medium.en`, 1.5 GB). English-only models preserve your language preference for the next time you use a multilingual model.

**Download** installs and selects a model. **Use** switches to an installed model. Open **…** beside an installed model to verify or repair it. Repairing another model also selects it. To remove a model, first switch to another one. The command `mumblctl install-model NAME` installs a verified copy without changing your selection. Until the selected model is installed, the dictation shortcut shows **Speech model not installed** on the dash, with the error cue if sound cues are on, instead of recording a take that could not be transcribed.

From a terminal, with Mumbl running:

```bash
mumblctl model list          # every model, * marks the one in use
mumblctl model list --json   # name, label, size, multilingual, installed, active
mumblctl model use tiny.en   # switch to an installed model
mumblctl model remove large-v3
```

`model use` verifies the installed copy before switching, like **Use**, and refuses while you are dictating. `model remove` refuses the model in use. Both accept the CLI names above, including `parakeet`, and refuse while Settings is installing or switching a model. They also accept the multilingual Whisper models `tiny`, `base`, `small` and `medium`, which Settings does not offer; `model list` shows those only once installed or in use. To download a model, use `mumblctl install-model NAME`, then `mumblctl model use NAME`.

### Settings from the terminal

With Mumbl running, `mumblctl settings` reads and changes the same settings as the Settings window:

```bash
mumblctl settings list                       # key = value, nested ones as group.key
mumblctl settings list --json                # every setting as one JSON object
mumblctl settings get indicator_position     # "bottom"
mumblctl settings set indicator_position top
mumblctl settings set text_cleanup.remove_fillers false
mumblctl settings set language null          # back to detecting the language
```

`set` takes a JSON value, or plain text for text settings. Each change is saved right away and acts like its control in Settings: `compute_device` reloads the model, `shortcut_mode` takes `hold`, `tap`, `hold_or_double_tap` or `double_tap_only`, `dictation_hotkey`, `raw_dictation_hotkey` and `cancel_hotkey` take a [shortcut](#change-the-shortcuts) such as `Ctrl+Alt+J`, and `language` takes a code Settings offers or `null`. Settings that hold lists are changed elsewhere: phrase replacements and app styles in Settings, and the vocabulary in Settings or with `mumblctl vocabulary`. Switch models with `mumblctl model use`, and pick the microphone in Settings. Change **Keep transcripts after quitting** and **Keep for** in Settings, since both can delete saved transcripts.

### Parakeet Unified English

If you already use Whisper, choose **Download** or **Use** under Parakeet Unified to switch. Mumbl checks the [731 MB Q8_0 conversion](https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf) of [NVIDIA Parakeet Unified English](https://huggingface.co/nvidia/parakeet-unified-en-0.6b) against its pinned SHA-256 checksum. Recognition runs locally with [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp).

Parakeet uses your vocabulary and the same **Transcribe while recording** setting as Whisper. Mumbl recognises completed phrases at pauses and delivers the text when you stop. Turn this setting off to process the entire recording at once. Parakeet skips screen context. Your saved preference applies again with Whisper.

### Parakeet v3 and Parakeet Ultra

Under **More models**, **Parakeet v3** (`parakeet-tdt-0.6b-v3`, 740 MB) and **Parakeet Ultra** (`parakeet-ultra`, 740 MB) bring Parakeet's speed to 25 European languages: Bulgarian, Croatian, Czech, Danish, Dutch, English, Estonian, Finnish, French, German, Greek, Hungarian, Italian, Latvian, Lithuanian, Maltese, Polish, Portuguese, Romanian, Russian, Slovak, Slovenian, Spanish, Swedish and Ukrainian. Parakeet Ultra is [Moondream's retrained Parakeet v3](https://huggingface.co/handy-computer/parakeet-ultra-gguf) with fewer errors. Both detect the spoken language on their own, so Settings shows **Language** as detected automatically while one of them is in use, and keeps your saved choice for Whisper, and they can't transcribe languages outside this list, such as Chinese or Japanese. Like Parakeet Unified, they use your vocabulary, skip screen context, and are checked against pinned SHA-256 checksums. To install one from a terminal, run `mumblctl install-model parakeet-tdt-0.6b-v3` or `mumblctl install-model parakeet-ultra`.

### Which build am I running?

Merging a feature or a fix updates the next release proposal. The version number changes when the release PR merges. Rebuild and install from its Git tag to see the exact release number.

The Settings sidebar and **Diagnostics → Copy diagnostics** show the build. `v0.6.0` is that release exactly. `v0.6.0-3-g6376b65` is a build 3 commits after v0.6.0, at commit `6376b65`, such as a pull-request test build. Before the first tagged release it reads `v0.5.3 (6376b65)`. A build made without git shows only the version number.

## First run

1. Start **Mumbl** from the application menu, or run `mumblctl show`.
2. A small dash appears at the bottom of the monitor containing your focused window.
3. The first launch opens a full-window onboarding: a short end-of-day scene with three jobs left before you head out. The speech model downloads in the top bar while you go through it.
   - **Wake the dash**: say anything. A larger copy of the dash listens to your microphone and turns into your voice's waveform. Pick another microphone there if nothing moves.
   - **Three jobs**: type a commit message in a mock terminal, then hold the shortcut and say a review reply and an email. A clock in the top bar keeps time. If Mumbl mishears a word, click **Teach** to add it to your vocabulary, say it again, or press Enter to move on.
   - **Wrap-up**: a summary compares your typing and speaking speed in words per minute, so lines of different lengths compare fairly.
   - **Polish**: a last page selects a rough draft for you and asks you to press the transform shortcut, Super + `R` (or Enter if you have not run `mumblctl bind-gnome`). With a local Ollama model set up, the draft is polished on this computer; without one, you see what Polish would do. The real dash stays hidden until the onboarding ends. **Set up Polish** opens the Transforms page; **Start dictating** closes Settings, and the dash is waiting at the bottom of your screen.

   Enter does each step's main action: finish typing, accept a take, or move on. Practice dictation during the onboarding skips local transforms, so the takes show exactly what Mumbl heard.

   Click **Start dictating** at the end, or **Skip** at any time. To run it again, choose **Diagnostics → Run setup again** or run `mumblctl setup`. Later, right-click the dash or open **Mumbl** from the application menu to open Settings on **Dictation**.
4. Focus a text field. Hold the left mouse button on the dash while speaking, then release it. You can instead hold **Windows-logo key + Ctrl** and release either key. Linux calls the Windows-logo key `Super` internally. On Wayland, first [enable keyboard access](#enable-wayland-hold-to-talk), or use the dash or a desktop-configured toggle shortcut.

   To dictate hands-free, choose a **Shortcut mode** in **Dictation → Recording**:
   - **Hold** (default): hold the chord while you speak and release it to finish.
   - **Hold or tap**: holding works as above. A quick tap starts a take that keeps recording until you press the chord again.
   - **Hold or double-tap**: holding works as above. Double-tap the chord to keep recording until your next press. A single quick tap ends its take after the double-tap window (0.4 s), like a short hold.
   - **Double-tap**: double-tap the chord to start and press it once to finish. Holding or a single tap does nothing, so the chord never opens the microphone by accident.

   To use other keys, see [Change the shortcuts](#change-the-shortcuts).

   In every mode except **Hold**, Escape (or the cancel shortcut you chose) cancels the recording. In **Hold**, turn on **Audio → Recording → Escape cancels in Hold mode** to cancel with it too, including takes started from the dash or `mumblctl toggle`. On Wayland, Escape is seen only with [keyboard access](#enable-wayland-hold-to-talk). **Hold or tap** is the former **Tap to toggle** switch, and an older Mumbl still reads it. Older Mumbl versions treat the double-tap modes as **Hold**.
5. The dash expands into a live volume waveform while recording and a small pulsing indicator while transcribing. Mumbl then copies the cleaned text and attempts automatic paste when the current desktop supports it. A recording stops by itself after 30 minutes, and what you said is still transcribed. Automatic transforms and voice prompts skip takes longer than about 1,000 words (or 1,000 characters in Chinese or Japanese) and insert them as dictated, because a local model could cut them short.

   To move the dash, choose **Dictation → Recording → Indicator**: **Bottom** (the default) or **Top**. Top needs an X display, which GNOME and KDE Wayland sessions provide through XWayland.

   To see your words as you speak, set **Dictation → Recognition → Transcribe while recording** to **On, show words**. It is off by default. As Mumbl finishes recognising each phrase, usually after you pause, its last few words appear above the waveform. They are the raw recognition, before cleanup and phrase replacements, and they disappear when you stop. The text you get is still delivered when you stop.
6. If insertion is unavailable, open **Settings → History** and click the copy icon beside the latest transcript. A checkmark confirms the copy.

Mumbl never presses Enter. To stop a recording or cancel processing, use **Cancel** at the top of any Settings page. Changes to recording preferences apply to your next recording.

Settings opens maximized. Use the title bar to restore the window, then drag an edge to resize it. Closing Settings leaves the dash running.

The installed app starts automatically when you sign in. Select **Quit Mumbl** in the sidebar to stop it for the current session.

## Finding settings

- **Dictation** controls the shortcut, microphone, model, language and transcription timing. **System default** follows the desktop input, except that when the default is a Bluetooth headset and an unmuted built-in, USB or other sound-card microphone is plugged in, Mumbl records from that one instead, and the Microphone row says so. Virtual inputs such as noise filters are not used for this. Mumbl checks every few seconds, so right after you connect a headset one dictation may still use it, and right after you unplug the wired microphone one dictation may fail with a message that the microphone is unavailable. Opening a headset microphone switches most headsets to low-quality call audio for as long as you record, which you would hear in music and calls. Turn off **Settings → Audio → Avoid Bluetooth microphones** to record from the headset anyway, or choose it as a specific device. If the headset is the only microphone, Mumbl uses it. Choosing a device pins that microphone. Select the speech model to compare options. If the selected model fails to load, choose **Verify / repair**.
- **Audio** shows silence detection and manages audio snippets. **Change microphone** returns to the input picker. **Compute** picks where speech recognition runs: **Automatic** uses an NVIDIA GPU when one is present and falls back to the CPU, **GPU** always uses the GPU worker, and **CPU** never touches the GPU. Changing it reloads the model. With **GPU** chosen and no usable GPU, dictation fails until you switch back; installs built without GPU support refuse **GPU**. The `MUMBL_ASR_BACKEND` environment variable (`auto`, `gpu`, `cuda`, `vulkan` or `cpu`), when set, overrides it. **Unload when idle** frees the memory (and GPU memory) the loaded model takes once Mumbl has not transcribed for 5, 15 or 30 minutes or an hour; it never unloads during a dictation or a transcription. The next dictation loads the model again while you speak, so a short one may take a few seconds longer. The default, **Never**, keeps the model loaded.
- **Output** controls cleanup, spoken clipboard splice, vocabulary, screen context, app styles, dictation signature, whether pasted text stays on the clipboard, and phrase replacements.
- **Transforms** discovers installed local Ollama models, configures the mode, timeout, inline voice prompt and instructions.
- **History** lets you search, compare raw vs. final diffs, copy or copy rewritten transcripts, delete one transcript or clear them all, and keep them after quitting.
- **Diagnostics** shows desktop capabilities, storage paths and helper commands. Select **Refresh** after reconnecting a microphone. **Copy diagnostics** includes the build and local paths. Review it before sharing.

### Transcript history

History starts in **Session only** mode. **Keep transcripts after quitting** saves up to 500 recent transcripts locally. Mumbl checks this preference at both the start and end of a recording. Enabling it leaves earlier session-only entries in memory until you quit or clear them.

With it on, **Keep for** sets how long saved transcripts last: **1 day**, **1 week**, **30 days** or **Forever** (the default). Mumbl deletes older ones from memory and disk at startup and then every 30 seconds, and right away when you pick a shorter time. Session-only transcripts stay until you quit.

When **Save audio snippets** is on, each transcript remembers its recording. Click **⋯** beside it and choose **Play recording** to open it in your audio player, or **Copy recording path** to attach it somewhere. The delete item then reads **Delete transcript and recording**. Only that per-transcript delete removes a recording: transcripts that expire, pass the 500-transcript limit or go with **Clear all…** leave theirs in the snippets folder, as do recordings saved before this version. If a recording can't be deleted, for example because the snippets folder is read-only, the transcript stays too and Mumbl shows the error, so you can fix it and try again.

To remove a single transcript, click **⋯** beside it and choose **Delete transcript**. It is removed from History and from the saved file right away, along with its recording if **Save audio snippets** saved one. If it was the latest transcript, `mumblctl copy-last` and `paste-last` have nothing to paste until your next dictation, rather than falling back to an older one.

Search matches the final text, the raw recognition output and the app name. Typing the start of a speech model name, such as `parakeet` or `base`, also finds transcripts made with that model (from this version on), and shows the model beside each match.

Turning retention off clears History and deletes saved copies. Clearing History also removes the current session’s transcript from `mumblctl copy-last`. **Clear all…** covers every entry, even when you have filtered the list. Confirm within four seconds. If deletion fails, use **Clear all…** again after fixing the file permissions. Clearing History, or turning retention off, leaves audio snippets alone. Recordings are saved only while **Audio → Save audio snippets** is on.

Expand **Compare raw & final** on any edited entry to view a highlighted diff between raw recognition output and the final transcript (side by side on wider windows). Click the sparkle icon beside the copy button to **Copy rewritten** text using Prose, Chat, Raw, Polish or Prompt Engineer without modifying the stored History entry.

## Overlay hover controls and Scratchpad

Hover over the idle dash to reveal Scratchpad, the hold-to-talk microphone, and
the transform button. The microphone stays centered over the dash. Moving away
collapses the controls after a short delay; recording uses the usual waveform.
Right-click the overlay to open Settings.

Scratchpad opens an editable window. Write or dictate into its focused editor,
copy everything, or insert your last transcript. Its contents survive closing
and reopening the window while Mumbl runs, but are not saved when you quit.
Mumbl pastes directly into the focused editor where supported. If the text
is missing, use **Insert last transcript**.

## Tray icon

Where the panel shows tray icons (KDE Plasma, Ubuntu's GNOME with its AppIndicator extension, and most other desktops), Mumbl adds one. Click it to open Settings, or open its menu for **Open Settings**, **Paste last dictation**, **Pause shortcuts**, a **Speech model** list of your installed models, **Launch at login** and **Quit Mumbl**. Choosing a model switches to it as `mumblctl model use` does. If an action fails, Settings opens to show why. **Quit Mumbl** is greyed out while you dictate, so a click can't throw away a take. **Pause shortcuts** stops the dictation shortcuts from starting a take, for a game or a meeting where you press those keys for other things. A take you started with the shortcut before pausing still finishes with it as usual, and the dash, the GNOME toggle shortcut and `mumblctl` still start dictation. The item then reads **Resume shortcuts**, and the icon's name reads **Mumbl (shortcuts paused)** where the panel shows it on hover. Mumbl always starts listening again after a restart. **Launch at login** writes Mumbl's own entry, `io.mumbl.Mumbl.desktop`, in `~/.config/autostart`; turning it off marks that entry hidden, which also overrides the entry the .deb installs for every user, and reinstalling with `install-user.sh` keeps it off. On a desktop without a tray, such as plain GNOME, Mumbl runs as before without the icon.

## Local text transforms

Hover the dash and click the sparkle to the right of the microphone to open a menu with
both transforms, **Auto-apply to dictation**, **Transform highlighted text**,
**Transform whole field**, and **More settings…**.
Prompt Engineer converts a rough request into an actionable AI prompt. Polish
edits grammar, clarity, and repetition while preserving the original meaning.
Neither mode is intended to answer or execute the dictated request.

Transforms use a separately installed Ollama service at `127.0.0.1:11434`.
Start Ollama, install a text-generation model, and pick it from the searchable
**Model** dropdown under **Settings → Transforms** (or type a model name when
Ollama is offline). Mumbl discovers installed local models from
`127.0.0.1:11434/api/tags`, skips remote/cloud aliases, and checks model
metadata before sending text so requests never leave this computer. You can also
configure the request **Timeout** (5–300 seconds, default 90 seconds) and edit
the instructions for each transform there. Blank instructions use the defaults.

For example, after installing Ollama from <https://ollama.com/download>, start
its service and run `ollama pull qwen2.5:7b`. Choose `qwen2.5:7b` from the model
dropdown. An instruction model is a good fit for these short edits; check that your
chosen model returns the finished text without a reasoning trace.

Choosing **Prompt Engineer** in the overlay menu selects the mode. To transform
text now, open Scratchpad, enter your text, and click **Prompt Engineer**. To
transform each new dictation, enable **Auto-apply to dictation** in the menu.

Auto-apply is off by default. When enabled, the selected transform runs after
recognition and cleanup, before delivery. Mumbl loads the Ollama model when you
start recording, because Ollama unloads it after 5 idle minutes by default; no
text is sent until you finish. Cancellation prevents late output from
being pasted. If Ollama is unavailable or a transform fails, the original text
remains in history and no automatic paste occurs. Original recognition text is
retained separately from successful transformed output.

Enable **Inline voice prompt** under **Settings → Transforms** to pass a one-off
rewrite instruction inside a dictation without enabling auto-apply globally. Say
`rewrite this <instruction>` at the start (followed by a colon, newline, or
sentence break) or end of a dictation—for example, *"Rewrite this as a polite
email. Tell Sarah I can't make Thursday."* Say `literal rewrite this` to keep
the words untouched.

In Scratchpad, click the selected transform to edit the whole passage, then use
**Undo transform** to restore the previous text. Editing is disabled while the
request runs. Requests use your configured timeout (default 90 seconds);
incomplete model output is rejected rather than replacing your text.

### Transform highlighted text or a whole field

Highlight text in any app and press Windows-logo key + `R` (see [Add the GNOME
shortcut](#add-the-gnome-shortcut)), or open the sparkle menu on the overlay and choose
**Transform highlighted text**. The selected mode rewrites it: Polish fixes
grammar and removes filler, and Prompt Engineer turns a rough request into a
prompt. The result replaces the highlighted text. The dash pulses while the
model works, then briefly shows the outcome, such as “Polished” or “Highlight
some text first.” Full errors appear in Settings. `mumblctl transform` does the
same from a terminal and prints the outcome.

To run the focused app’s Output pipeline (smart punctuation, filler removal,
phrase replacements, app style, and local Ollama transform when enabled with a
model; dictation-only spoken commands and voice prompts stay off for typed text,
and indented code or bullet lists keep their spacing) on already-typed text in an
entire field, press Windows-logo key + Shift + `R`, choose **Transform whole
field** from the sparkle menu, or run `mumblctl transform-field`. Whole-field
transform requires X11 with an identifiable non-terminal window: Mumbl blocks
recognized standalone terminals (because `Ctrl+C` sends SIGINT in a shell), and
you should avoid running it inside unrecognized terminals or IDE integrated
terminal panes. Mumbl snapshots plain-text, PNG, or empty clipboards (rich HTML,
copied files, and oversized clipboards are refused rather than downgraded or
overwritten), captures the field with `Ctrl+A` / `Ctrl+C`, verifies focus and
field contents right before replacing with `Ctrl+A` / `Ctrl+V`, and restores your
previous clipboard after a brief settle window if nothing newer replaced it. If
you edit, switch tabs, or change focus while the model works, Mumbl leaves the
field untouched and puts the rewritten text on the clipboard (unless the
clipboard now holds an unpreservable format).

On X11, Mumbl returns focus to the original window before pasting. If it
cannot identify that window, the selection changes or automatic paste is
unavailable, Mumbl copies the result to the clipboard. Selections over about
6,000 characters are refused so the local model sees all of the text. On X11
some apps keep their last
highlight after you click away, so highlight the text right before pressing
<kbd>Super</kbd>+<kbd>R</kbd>. Reading the selection needs `xclip` on X11 or
`wl-paste` on Wayland. Starting a dictation while a transform runs cancels the
paste. Terminals can't replace highlighted text, so there highlighted rewrites
are copied for you to paste.

## Change the shortcuts

Open **Settings → Dictation** and click a shortcut. Press the new keys, which show as they go down, and let go to save them. If they can't be used, the row turns red, says why and waits for others. Escape, the cross or a click elsewhere keeps the current shortcut. **Reset** or **Clear** goes back to the default.

- **Hold to dictate** (`dictation_hotkey`): Ctrl + Super by default. Every **Shortcut mode** works with it.
- **Raw dictation** (`raw_dictation_hotkey`): not set by default. It works like the dictation shortcut, but that take skips cleanup, replacements and Transforms, as `mumblctl start --raw` does. History marks it **Raw**.
- **Cancel recording** (`cancel_hotkey`): Escape by default. It also works while you hold the dictation keys, but not with other modifiers, so Alt + Escape is still the desktop's.

A shortcut is two or more of Ctrl, Alt, Shift and Super, or one key with or without them. A key that types or moves the cursor needs Super, or Ctrl and Alt together: apps use nearly every other combination, such as Ctrl + `Z`. F4, F6 to F9, F13 to F24, Insert, Pause and Scroll Lock work alone; apps use the other function keys. Mumbl refuses a shortcut that overlaps another of its own, the Ctrl + `V`, Ctrl + Shift + `V`, Ctrl + `C` and Ctrl + `A` it presses for you, or, on GNOME, the four that [`mumblctl bind-gnome`](#add-the-gnome-shortcut) adds. It also refuses shortcuts desktops use by default, such as Alt + Tab, Alt + F4, Super + `L` and Print Screen, and on GNOME ones such as Super + `A` and Ctrl + Alt + `D`. It can't see shortcuts you added or changed in your desktop's settings, or unusual ones in your apps.

On X11 the two thumb buttons of a mouse work too, as **Mouse 4** and **Mouse 5** (X11 itself calls them 8 and 9). While one is a Mumbl shortcut, other apps no longer get it, so a browser doesn't go Back when you dictate. They get it back while the shortcuts are paused, and a cancel button is Mumbl's only during a recording. X11 also holds back other clicks and scrolling while you keep the button down, so click the text field first, or use a hands-free **Shortcut mode**. Keyboard shortcuts still reach the app you are typing in, so pick one it doesn't use. On X11, letters follow the keyboard layout in use, also when you switch it, and other keys go by their place on a US keyboard. On Wayland all of them do, and only the left Alt key counts, since the right one is AltGr on many keyboards.

From a terminal:

```bash
mumblctl settings set dictation_hotkey "Mouse 4"
mumblctl settings set raw_dictation_hotkey Shift+F9
mumblctl settings set raw_dictation_hotkey null      # no raw shortcut
```

An older Mumbl ignores these settings and listens for Ctrl + Super.

## Add the GNOME shortcut

Run this once after installing the package:

```bash
mumblctl bind-gnome
```

This optional command adds four shortcuts: Windows-logo key + `T` starts and stops hands-free dictation (`mumblctl toggle`), Windows-logo key + `R` transforms the highlighted text with the selected mode (`mumblctl transform`), Windows-logo key + Shift + `R` cleans and transforms the entire focused field (`mumblctl transform-field`), and `Ctrl` + `Alt` + `V` pastes the last dictation again into the focused field (`mumblctl paste-last`). It refuses a key GNOME already uses and names the setting that has it; if only `Ctrl` + `Alt` + `V` is taken, it adds the other three and skips that one. Running it again keeps your other custom shortcuts. Hold-to-talk, whatever its shortcut, does not require this command. The GNOME toggle is a separate shortcut. Mumbl must already be running.

## Enable Wayland hold-to-talk

On Wayland, Mumbl needs read access to keyboard event devices to detect when the shortcut is pressed and released while another app has focus. This opt-in system rule gives the active desktop user access to **all raw keyboard events**, including typed keys. Enable it only if you accept that access for processes running as your user.

For a Debian package installation, run:

```bash
sudo /usr/share/mumbl/enable-wayland-hold.sh
```

For a user-local installation, run `sudo ~/.local/share/mumbl/setup/enable-wayland-hold.sh` (adjust the path if `XDG_DATA_HOME` is customized). From a source checkout, run:

```bash
sudo ./scripts/enable-wayland-hold.sh
```

Restart Mumbl afterward. The rule survives reboots and applies to newly connected keyboards. If Diagnostics still says keyboard access is not enabled, reconnect your keyboard or sign out and back in. To disable the rule, remove `/etc/udev/rules.d/71-mumbl-keyboard.rules`, reload udev rules, and sign out and back in.

Normal shortcut workflow (after `mumblctl bind-gnome`, or your own shortcut running `mumblctl toggle`):

1. Focus the application where the text belongs.
2. Press Windows-logo key + `T` to start recording.
3. Speak.
4. Press Windows-logo key + `T` again to stop and transcribe.
5. Mumbl pastes automatically. Check the field and copy from **History** if needed.

Change the key later in **GNOME Settings → Keyboard → Keyboard Shortcuts → Custom Shortcuts**.

## KDE shortcut

Open **System Settings → Shortcuts → Custom Shortcuts**, create a command shortcut, and use:

```bash
/usr/bin/mumblctl toggle
```

Add a second shortcut running `/usr/bin/mumblctl transform` to transform the
highlighted text. Choose key combinations that are not already assigned. Mumbl
must be running.

## Raw dictation

`mumblctl toggle --raw` and `mumblctl start --raw` record one take that skips text cleanup, app styles, phrase replacements, auto-applied Transforms, voice prompts and the dictation signature. You get the words exactly as the speech model wrote them, without the space Mumbl normally adds to continue your previous dictation, which helps for code, commands and names that cleanup would change. The speech model, language and vocabulary still apply, and the take is delivered and kept in **History** as usual. Bind either command to its own shortcut, for example a second GNOME or KDE custom shortcut beside `mumblctl toggle`. `mumblctl stop` ends a raw take like any other. Raw takes need both the running app and `mumblctl` from this version or later: an older `mumblctl` ignores `--raw` and starts an ordinary take.

## Automatic paste

Mumbl copies each completed dictation and sends a paste shortcut where supported. This also applies if you turned off automatic paste in an earlier version. Applications rarely confirm receipt, so check the target field. If the text is missing, copy it from **History** and paste it manually.

After an automatic paste, Mumbl puts back what you had copied before, once the paste has had a second to land. It restores plain text, PNG images and an empty X11 clipboard. Formatted text, such as a copy from a web page, comes back as plain text. Copied files, very large clipboards and an empty Wayland clipboard are left holding the transcript. If you copied something new in the meantime, Mumbl keeps your copy. When Mumbl only copies the transcript and does not paste it, the transcript stays on the clipboard. If a paste missed, use `mumblctl paste-last` or **History** rather than `Ctrl` + `V`. To keep every dictation on the clipboard after it is pasted, turn on **Keep on clipboard** under **Settings → Output**.

If a paste missed, focus the right field and press `Ctrl` + `Alt` + `V` (added by `mumblctl bind-gnome`), or bind your own shortcut to `mumblctl paste-last`. It pastes the last transcript, the same text `mumblctl copy-last` copies, into the window that has focus now. It refuses while you are dictating and after History is cleared. Where automatic paste is unavailable, such as multi-line text in a terminal, it leaves the transcript on the clipboard.

On X11, Mumbl identifies the focused window when recording starts and tries to return to it. If it cannot identify that window or restore and verify focus, it leaves the transcript on the clipboard. If you copy something else while Mumbl returns to the window, it keeps your copy, skips the paste and you can copy the transcript from **History**. On Wayland, keep the intended field focused until the text appears.

For recognised X11 terminals such as GNOME Terminal, Konsole and kitty, Mumbl uses `Ctrl+Shift+V`, removes trailing line breaks and leaves multiline text on the clipboard for review. Each dictation starts a new command without a leading space. For xterm, urxvt and Wayland terminals, dictate into Scratchpad first and copy the reviewed text into the terminal.

## Sound cues

Turn on **Settings → Audio → Play sound cues** to hear a short tone when recording starts, stops, is cancelled or fails, so you don't have to look at the dash. Choose **Classic**, **Soft** or **Click** under **Sound**, and set **Volume**. Each change plays a preview. Cues are off by default, and they play through `paplay` (in the `pulseaudio-utils` package that also provides `parec`). If `paplay` is missing or the sound server is busy, dictation carries on silently. The start tone is under a tenth of a second, but on speakers the microphone may pick it up at the very beginning of a recording, and a take where you then say nothing may briefly show Processing before it is discarded. Use headphones, **Click** or a lower volume if that matters. A take with no speech plays the start and stop tones but no error tone.

## Quiet other sound while recording

**Settings → Audio → Other sound while recording** can **Mute** your speakers or headphones, **Lower** them (**Lower to** sets how far, 20% of the volume by default), or **Pause media**, while you dictate. That stops music, videos and calls from playing over your voice. It starts once a take has recorded for 0.3 s, so a quick tap never touches the volume. When the recording stops, is cancelled or Mumbl quits, Mumbl puts back only what it changed: if you change the volume or unmute during the take, your change stays. Mute and Lower apply to the default output as it is 0.3 s into the take, using `pactl`; without `pactl` they change nothing. If that output is unplugged during the take, Mumbl can't put it back, and it may return muted or lowered. Turn on **Only on speakers** to leave the sound alone when it plays through headphones or a headset, which the microphone can't hear; Mumbl tells them apart from the output's port or device type in `pactl`, and quiets the sound or pauses media when it can't tell. Playback keeps running while muted or lowered. **Pause media** instead pauses players that are playing, such as Spotify, VLC or a browser tab, through their media controls (MPRIS, using `dbus-send`), and when the take ends resumes only the ones Mumbl paused that are still paused: a player you resumed, stopped or closed during the take is left alone. Players without media controls keep playing, and without `dbus-send` nothing is paused. A player that takes more than a second to answer may stay paused after the take. If Mumbl crashes mid-take, set the volume back or resume your player yourself. The default is **Leave as is**.

## Save an audio snippet

Enable **Settings → Audio → Save audio snippets**, then dictate normally. Each completed recording is saved as a playable WAV containing the original microphone audio, before trimming or text cleanup. This also saves recordings whose transcription fails. Cancelled recordings and taps too short to capture usable audio are discarded.

Use **Open latest snippet**, **Copy file path**, or **Open snippets folder** in **Audio** to find the recording and attach it for troubleshooting. Files are saved under `~/.local/share/mumbl/snippets` (or your XDG data directory), with unique filenames. WAV files are mono, 16 kHz, 16-bit PCM, roughly 32 KB per second.

Saving is off by default and the switch applies when you start a recording. Files remain local until you choose to share them. Turning saving off stops new exports; deleting a transcript from History deletes its recording, and the snippets folder holds the rest until you delete them. This cannot recover audio from earlier dictations made with saving disabled.

## Text cleanup

Open **Settings → Output → Text cleanup**. Changes apply to the next recording. Cleanup runs locally after the recognized chunks have been joined, with no additional model or download. The raw transcript remains available alongside the cleaned result.

**Smart punctuation** is on by default. It collapses extra spaces, fixes ordinary punctuation spacing, capitalizes sentence starts, and adds terminal periods. It preserves single line breaks and paragraphs and avoids rewriting addresses, decimals, and common abbreviations. With English cleanup, it also restores the usual capitals of common tech terms: `github` → `GitHub`, `prs` → `PRs`, and spelled `a p i` → `API`. Paths, file names and options such as `/usr/bin/ssh` and `--json` are left alone. If your vocabulary spells one of these terms differently, such as `Github`, your spelling wins; a term that one of your phrase replacements mentions is left for that replacement.

**English cleanup** is on by default. Disable it for dictation where English-specific rules are unwanted. It does not force the recognition language:

- **Remove fillers** is enabled within English cleanup. It removes `um`, `uh`, comma-delimited `like`, and clearly delimited uses of `you know`, `basically`, and `sort of`. It also removes stuttered words such as `I I think` and `the the`, and a phrase at the start of a sentence that begins with `I`, `we`, `he`, `she` or `they` and restarts after a comma: `we should, we should go` keeps one copy. Intended doubles such as `that that`, `talk to to`, `the dog the dog food`, `the things we say we say` and `I know, I know.` stay. It preserves `I like it`, `Do you know the answer?`, and `a sort of bird`. Filler-only recordings insert nothing and leave the clipboard unchanged.
- **Spoken commands** is on by default. `new line`, `new paragraph`, `comma`, and `period` become their corresponding characters. For example, `hello comma world period new paragraph next thought` becomes two paragraphs: “Hello, world.” and “Next thought.” These phrases are reserved whenever the switch is enabled; say `literal period` or `literal new line` to insert the words. Quoted mentions are preserved. Command-only dictation can insert just a line break or punctuation mark. `open quote` and `close quote` (or `end quote`) wrap the words between them in straight quotes; say both in the same recording. `hashtag launch` becomes `#launch`; after `a` or `the`, or before words like `the` and `is`, it stays a word (`add a hashtag`), and `literal hashtag` always keeps it.
- **Spoken clipboard splice** is off by default under **Spoken commands**. When enabled, saying `my clipboard` inserts your current clipboard text inline in quotes without running cleanup inside it or mutating it with trailing punctuation. Spliced clipboard text becomes part of the transcript (so it is stored in History when History is enabled and sent to local Ollama if transforms run). Say `literal my clipboard` to keep the words.
- **Numbers and dates** is on by default. Examples: `three pm` → `3pm`, `three thirty pm` → `3:30pm` (dotted `p.m.` is kept: `3:30 p.m.`), `twenty three items` → `23 items`, and `September twenty second` → `September 22`. Quantities are limited to 0–99 with common units such as items, people, minutes, hours, days, pages, files, meters, and miles. Calendar days must be digits or ordinal words. Explicit numeric years are retained and invalid dates remain unchanged. Relative dates, ambiguous numeric dates, larger numbers, fractions, currencies, and spoken years are left alone.

You can also set an optional **Dictation signature** under **Settings → Output** to append a short note (such as `— Dictated with Mumbl`) to dictated text. It is left blank by default and is never appended in terminals or apps using the Raw style.

The former experimental clean speech bias has been removed because Whisper could return its example sentence instead of the recorded speech. Old configurations still load, but the setting is ignored.

Phrase replacements run last, in the order listed. Their output is not interpreted again as fillers or commands. Cleanup runs once per recording; literal command escapes are likewise interpreted only once.

## Phrase replacements

Enter the phrase your speech model commonly produces on the left and the desired literal text on the right, then press **Add**. Replacements run in order. With **Smart punctuation** on, a **Whole words only** replacement that starts a sentence and has no capitals is capitalized, so `gonna` → `going to` gives "Going to be fine." These stay exactly as typed: text with its own capitals, such as `iPhone`; addresses, paths and calls, such as `me@example.com`, `src/` or `len()`; and a rule that changes only the case, such as `NPM` → `npm`. A replacement that opens with a plain lowercase word, such as `kubectl`, `git commit` or `dbg!`, does get the capital; use the **Raw** app style where you dictate commands. Mumbl keeps the unmodified raw transcript for recovery.

## Vocabulary

In **Settings → Output → Vocabulary**, list names and specialist terms, one per line or separated by commas, spelled as they should appear. Mumbl passes them to the speech model as hints.

If the model still mishears a term the same way, give Mumbl the misheard spellings from a terminal while Mumbl is running:

```bash
mumblctl vocabulary add NeMo --sounds-like nemo,neemo
mumblctl vocabulary list
mumblctl vocabulary remove NeMo
```

Each spelling becomes a whole-word replacement that ignores case, so `nemo` and `Neemo` both become `NeMo`, while `nemotron` stays as it is. Spellings run after your phrase replacements, so a phrase replacement still sees what the speech model heard, and a spelling also applies to the text a phrase replacement wrote. Only the term itself is passed to the speech model. `add` merges new spellings into a term that is already listed, ignoring case. A term or spelling can't contain a comma. Settings lists the spellings under the vocabulary; removing a term there removes its spellings too. If you are editing the vocabulary in Settings when `mumblctl` changes it, the list you save in Settings replaces the change, as with any other setting. A spelling whose term contains a period can still produce stray text; see #142. Older Mumbl versions keep the terms but ignore the spellings.

To move a vocabulary between machines or edit it in a spreadsheet, use CSV. In **Settings → Output**, **Import CSV…** and **Export CSV…** under the vocabulary open a file chooser (zenity, or kdialog on KDE; with neither installed, Settings says so and the commands below still work). Export saves to `mumbl-vocabulary.csv` in your home folder unless you pick another name, and asks before replacing a file. From a terminal:

```bash
mumblctl vocabulary export > vocabulary.csv
mumblctl vocabulary import vocabulary.csv
```

Each row holds a term followed by its spellings, for example `NeMo,nemo,neemo`, separated by commas, with no header row. Import merges rows into the vocabulary the way `add` does: a term already listed, in any case, gets the new spellings and is not listed twice. Blank rows, empty cells and quoted cells from a spreadsheet are fine; a row with an empty first cell is skipped. If any cell contains a comma, a line break or a control character such as a tab, nothing is imported. Export quotes a term that already contains a comma, such as one saved by an older version, so the file stays readable, but import refuses it.

## Try your rules

At the bottom of **Settings → Output**, **Try it** previews what cleanup makes of a new dictation. Type a sentence the way you would say it, for example `um see you tuesday I mean wednesday comma new line thanks`, and pick the app style to preview. The result updates as you type and uses your current cleanup switches, phrase replacements and vocabulary spellings. The preview runs locally and does not save to History, copy to the clipboard or run Transforms. A real dictation can still differ: the speech model may already add capitals and punctuation, a dictation that continues the previous one in the same window gets a joining space or the next list number, and auto-applied Transforms rewrite the text afterwards.

## Transcribe a recording

To turn an existing recording into text, run:

```bash
mumblctl transcribe meeting.m4a
mumblctl transcribe interview.mp3 --model large-v3-turbo-q5_0 --language de --json
```

Mumbl reads WAV, MP3, M4A, MP4 and MOV (AAC audio), FLAC, Ogg Vorbis, MKV and WebM (Vorbis audio, not Opus), AIFF and CAF files, and uses the audio track of a video. It transcribes with your current speech model, language and vocabulary unless you pass `--model` or `--language`, and prints the recognised text without cleanup. `--json` prints `{"text": …, "model": …, "language": …}` instead. The model must be installed; Mumbl itself doesn't need to be running. Nothing is pasted, copied or saved to History, and the converted audio has no file name on disk, so nothing is left behind even if you press Ctrl+C. Long recordings are sent to the model 30 seconds at a time, so a word spoken exactly at a 30-second mark can be split. If the recording contains no speech, the command prints a message and exits with status 4.

You can also drag recordings from your file manager onto any Mumbl Settings page except first-run setup and the model comparison. Mumbl transcribes each one in the background the same way and writes the text to a new file beside it, `meeting.txt` for `meeting.m4a`. It never overwrites a file: if `meeting.txt` exists it writes `meeting (2).txt`. A line at the bottom of the window says when the file is written, or why it failed. If it is too long to fit, scroll it with the mouse or Page Up and Page Down. While one drop is transcribing, Mumbl ignores further drops until it finishes. Dropping needs an X11 session or XWayland, which GNOME and KDE Wayland sessions provide. The file is transcribed by a second copy of the speech model, so it briefly uses extra memory if your model is already loaded.

## Diagnostics and recovery

Check this machine:

```bash
mumblctl doctor
```

Useful controls:

```bash
mumblctl status
mumblctl toggle
mumblctl toggle --raw
mumblctl cancel
mumblctl copy-last
mumblctl paste-last
mumblctl transform
mumblctl transform-field
mumblctl vocabulary list
mumblctl model list
mumblctl show
mumblctl setup
```

To test insertion without recording, run the following command and focus a disposable editor during the three-second countdown.

```bash
mumblctl test-insert "Mumbl insertion test"
```

This test attempts to paste into whichever field has focus when the countdown ends, including on X11.

`mumblctl show` launches Mumbl if it is not running and brings the existing window back when it is running. `mumblctl setup` does the same and replays the onboarding. The status, recording, cancellation, and transcript commands require the app to be running.

If no text appears, click the copy icon in **History**, return to the destination, and paste manually. For poor recognition, check that the waveform reacts to speech and choose the microphone closest to you. Try Parakeet Unified for English or Whisper Turbo Q5 for multilingual dictation. With a GPU, you can also try Whisper Large v3. Whisper Tiny and Base use less CPU but make more recognition errors.

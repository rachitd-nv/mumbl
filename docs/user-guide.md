# Mumbl user guide

## Install or upgrade

From the project directory:

```bash
sudo apt install ./target/package/mumbl_0.5.3_amd64.deb
```

The model is stored in your user account and is not bundled into the package. Install it once:

```bash
mumblctl install-model large-v3-turbo-q5_0
```

Optionally install the small voice activity model as well. It trims silence before recognition, speeds up short dictations, and stops silent recordings from producing phantom words:

```bash
mumblctl install-model silero-vad
```

`large-v3-turbo-q5_0` is the default, shown as **Best (compact)** with a Recommended badge in Settings. It is roughly 574 MB, recognises any language, and is the most accurate choice that still runs acceptably on a CPU. For a GPU, **Best (faster)** (`large-v3-turbo`, 1.6 GB) uses the unquantised Turbo model, while **Best (accuracy)** (`large-v3`, 3.1 GB) prioritises accuracy over speed. The English-only profiles are smaller and faster: Fast (`tiny.en`, 75 MB), Balanced (`base.en`, 142 MB), Accurate (`small.en`, 466 MB), and Precise (`medium.en`, 1.5 GB, slow without a GPU). Each row on the Model page shows whether a profile is English-only or handles any language. Install any of them from Settings or with `mumblctl install-model NAME`. The model download is verified against the checksum supplied by the model host. Mumbl works offline after installation.

## First run

1. Start **Mumbl** from the application menu, or run `mumblctl show`.
2. A small dash appears at the bottom of the monitor containing your focused window.
3. Right-click the dash or open **Mumbl** from the application menu to open Settings. On the Audio page choose the microphone nearest to you. On the Model page keep the recommended Best (compact) model, or pick a smaller English-only one on a slow machine. On the Text page confirm automatic paste is enabled.
4. Focus a text field. Hold the left mouse button on the dash while speaking, then release it. You can instead hold **Windows-logo key + Ctrl** and release either key. Linux calls the Windows-logo key `Super` internally.
5. The dash expands into a live volume waveform while recording and a small pulsing indicator while transcribing. It then restores the original target window, pastes the cleaned text, and collapses.
6. If insertion is unavailable, open Settings and use **Copy** next to the last transcript on the Overview page.

Mumbl never presses Enter. It does not permanently save transcripts or recorded audio.

The installed app starts automatically when you sign in. Use the **Quit** button in settings to stop it for the current session.

## Add the GNOME shortcut

Run this once after installing the package:

```bash
mumblctl bind-gnome
```

This optional command adds Windows-logo key + `Shift+Space` as a hands-free toggle shortcut. Normal X11 hold-to-talk uses the **Windows-logo key + Ctrl** and does not require this command. Mumbl must already be running.

Normal shortcut workflow:

1. Focus the application where the text belongs.
2. Press Windows-logo key + `Shift+Space` to start recording.
3. Speak.
4. Press Windows-logo key + `Shift+Space` again to stop and transcribe.
5. In manual mode, press `Ctrl+V`. In automatic mode, Mumbl attempts the paste for you.

Change the key later in **GNOME Settings → Keyboard → Keyboard Shortcuts → Custom Shortcuts**.

## KDE shortcut

Open **System Settings → Shortcuts → Custom Shortcuts**, create a command shortcut, and use:

```bash
/usr/bin/mumblctl toggle
```

Choose a key combination that is not already assigned. Mumbl must be running.

## Delivery modes

**Manual mode** copies the completed transcript; you decide when and where to paste it. Enable it by turning off automatic delivery in Settings.

**Automatic mode** copies the transcript and sends a paste shortcut to the application focused at delivery time. Test it in a disposable text editor first. Automatic delivery reports an attempt because arbitrary applications do not acknowledge receipt.

Terminals should use manual mode. Review multiline text before pasting it into a shell.

## Phrase replacements

Enter the phrase Whisper commonly produces on the left and the desired literal text on the right, then press **Add**. Replacements run in order. Mumbl keeps the unmodified raw transcript for recovery.

## Diagnostics and recovery

Check this machine:

```bash
mumblctl doctor
```

Useful controls:

```bash
mumblctl status
mumblctl toggle
mumblctl cancel
mumblctl copy-last
mumblctl show
```

To test insertion without recording, focus a disposable editor and run:

```bash
mumblctl test-insert "Mumbl insertion test"
```

It waits three seconds before attempting the paste.

`mumblctl show` launches Mumbl if it is not running and brings the existing window back when it is running. The status, recording, cancellation, and transcript commands require the app to be running.

If no text appears, use **Copy** on the Overview page, return to the destination, and paste manually. For poor recognition, first check that the ribbon clearly reacts to speech, choose the microphone physically closest to you, and use the recommended Best (compact) model or, with a GPU, Best (accuracy). Fast and Balanced use less CPU but make more recognition errors.

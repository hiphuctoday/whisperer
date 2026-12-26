# Whisperer

A soundboard for Windows. Play memes and music through your microphone in
Discord and in games such as Valorant, using hotkeys that work while you play.

Your friends hear your voice and the sounds together. You hear the sounds in
your own headphones.

## Download

Get **Whisperer-Setup** from the
[latest release](https://github.com/hiphuctoday/whisperer/releases/latest).
It needs 64-bit Windows 10 or 11, and no administrator rights.

The installer isn't code-signed, so Windows may say it "protected your PC". To
continue, click **More info**, then **Run anyway**. You can compare the file
with the SHA-256 checksum published next to it.

## Set up

1. Start Whisperer and click **Install VB-CABLE**. This downloads the virtual
   microphone from its maker, [VB-Audio](https://vb-audio.com/Cable/), and opens
   their installer. Allow it, click **Install Driver**, and restart the PC.
   VB-CABLE is donationware: free to use, and you can
   [pay for it](https://vb-audio.com/Services/licensing.htm) if you find it useful.
2. Open Windows **Settings > System > Sound**. If the cable became your default
   output or input, change them back to your headphones and real microphone.
3. Start Whisperer again. It finds the cable by itself. Open the settings (gear
   icon) and check that **Your microphone** is your real one, and that **Hear sounds
   on** is your headphones. Using speakers there lets your microphone pick sounds up twice.
4. In Discord (**Settings > Voice & Video**) and in each game's voice settings,
   choose **CABLE Output** as the input device.
5. In Discord, turn off noise suppression (Krisp), echo cancellation and
   automatic gain control. They treat music as noise and ruin it.

Discord's **Mic Test** plays back what your friends will hear.

## Use

- **Add sounds** or drop files on the window: mp3, wav, ogg, flac, m4a, up to
  20 minutes each. Whisperer keeps its own copy of each file.
- Click a sound to play it, and click it again to stop. Different sounds overlap.
- Right-click a sound, or click its **...**, to rename or remove it, or to set its
  volume and hotkey. The hotkey plays and stops it, just like a click.
- **Stop all** gets its hotkey in the settings.
- The volumes at the bottom are for your voice, the sounds your friends hear,
  and the sounds you hear. Click the microphone icon to mute yourself.

Numpad keys, function keys, and combinations with Ctrl or Alt work best. A
hotkey goes only to Whisperer, so binding plain `W` would stop you walking
forward in your game. Such keys are
shown in orange, and keys that another app already uses in red.

## Good to know

- **Push-to-talk:** hold your voice key while a sound plays. Whisperer doesn't
  press it for you, because games with anti-cheat may object to simulated keys.
- **Keep Whisperer running.** While it is closed, friends can't hear you unless
  you switch the input device back to your real microphone.
- **Anti-cheat:** Whisperer uses only the normal Windows hotkey and audio
  features and never touches the game. No one but the game's maker can promise
  how their anti-cheat behaves, though.
- **Updates:** once a day, Whisperer asks GitHub whether there is a new version and
  shows a banner if so. It only updates when you click **Update now**, never in the
  middle of a game. You can turn the check off in the settings.
- **Memory:** sounds are kept ready to play, at about 11 MB per minute of audio.
- Settings and sounds are stored in `%APPDATA%\whisperer`.

## Build

Needs [Rust](https://rustup.rs) 1.95 or newer.

```
cargo build --release    # creates target\release\whisperer.exe
cargo test
cargo test -- --ignored  # opens this PC's real audio devices, silently, and
                         # downloads VB-CABLE to check it, without installing
```

To publish a release, set the version in `Cargo.toml`, commit, and push a tag
such as `v0.1.0`. GitHub Actions then builds the installer and publishes it.

## License

[MIT](LICENSE). The libraries it uses have their own licenses, listed in
`THIRD-PARTY-LICENSES.html` next to the installed app. VB-CABLE is a separate
product of VB-Audio and is not included.

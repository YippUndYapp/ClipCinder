![ClipCinder](assets/banner.png)

# ClipCinder

**Clips and playtime for your PC games. Written in Rust, light on your machine, no account.**

ClipCinder saves the last moments of your game with one key press and counts how long you actually play. You can share both.

## Your playtime, ready to show

- Games are detected automatically, also while ClipCinder sits in the tray
- Names come from Steam, Epic or the game itself. A game that is not detected can be added by picking its .exe; those carry a (+) and can be renamed, so they never mix with detected games
- A library of your games with 7 days, 30 days, year and all time
- Share one game or your top 5 as a picture or as text: 5 templates, 3 formats, your own colors, lines and GIF stickers
- Your playtime is stored encrypted, backed up daily and kept when you uninstall. Copy the backup to a USB stick and read it in on your new PC

## Built in Rust to stay out of the way

One native program, no built-in web browser. Video is encoded by your graphics card.

Measured while recording the screen (16-core CPU, NVIDIA card, idle desktop, no game running):

| What | Load |
|---|---|
| ClipCinder | about 1.5 % of one CPU core |
| ffmpeg (does the video) | 8 to 10 % of one CPU core |
| Both together | under 1 % of the whole CPU |
| Memory | 230 to 290 MB |
| Video encoder of the graphics card | about 19 % |

In the tray nothing is drawn.

## Clips and recordings

- One folder per game in your clip folder, and deleting right in the program, always after asking
- Save the last 10 seconds up to 10 minutes (Alt+F10)
- Record (Alt+F9), take screenshots (Alt+F11), set bookmarks (Alt+F8)
- Up to 5 separate audio tracks in one file: game, microphone, apps, desktop, music
- Your music player gets its own track and stays out of the others
- Library with search, favorites and hover preview
- Editor: trim, set the volume per track, export for Discord or your video editor
- Upload a clip and share a link that plays in the browser, gone after 24 hours (max 25 MB, 3 per hour)

## Updates

ClipCinder looks for new releases and shows what changed before you install. Automatic updates are off until you switch them on.

## Stream Deck

Clip, screenshot, long recording, bookmark and open, each on its own key.

The installer can set up the plugin for you. To install it by hand, download `com.clipcinder.streamdeck.streamDeckPlugin` from the [latest release](https://github.com/YippUndYapp/ClipCinder/releases/latest) and double-click it.

## Install

1. Download the installer from the latest release
2. Follow the setup. The installer is not signed, so Windows may warn you: choose "More info", then "Run anyway"

ffmpeg is included.

Windows 11. Encoding uses NVIDIA, AMD or Intel hardware, or the CPU. So far only NVIDIA has been tested.

10 languages: English, German, French, Spanish, Italian, Portuguese (Brazil), Russian, Korean, Chinese (simplified and traditional). Not yet checked by native speakers.

## Your data

No account. Clips stay on your PC unless you upload one. The internet is used for game artwork (can be switched off), GIF links you paste, uploads you start and a daily check for new versions on GitHub.

## Build from source

You need Rust and ffmpeg. A build from source keeps its own playtime, separate from the released program.

```
cargo build --release
```

## License

MIT

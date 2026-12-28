<p align="center"><img src="public/img/logo.svg" width="128" alt=""/></p>

<h1 align="center">gmpublisher</h1>

<p align="center">Publish, update, download and extract Garry's Mod Workshop addons.</p>

<p align="center"><b><a href="https://github.com/Augaton/gmpublisher/releases/latest">Download</a></b> · <a href="#installation">Installation</a> · <a href="#command-line">Command line</a> · <a href="https://github.com/Augaton/gmpublisher/issues">Report a problem</a></p>

![The addons you published on the Workshop](https://user-images.githubusercontent.com/14863743/115953601-5f1a7400-a4e4-11eb-831c-d6a924afbf33.png)

This is a fork of [gmpublisher by William Venner](https://github.com/WilliamVenner/gmpublisher), with [more features and fixes](#what-this-fork-adds).

## Features

* **Publish and update** your addons without gmad or gmpublish, with an animated GIF as the icon if you like
* **Download and extract** many Workshop items or whole collections at once
* **Browse, search and extract** your installed addons and any GMA file, including old formats
* **See which addons take up the most space** on your disk
* **Update addons from a script** with the [command line](#command-line)

What doesn't need the Workshop also works without an Internet connection.

| Update an addon | Download and extract |
|---|---|
| ![The form to update an addon](https://user-images.githubusercontent.com/14863743/115954341-5b88ec00-a4e8-11eb-8f27-c03d43df165a.png) | ![The downloader](https://user-images.githubusercontent.com/14863743/115953639-9db02e80-a4e4-11eb-935d-bad41cd30bde.png) |
| **Search your addons** | **Find the largest addons** |
| ![The search results](https://user-images.githubusercontent.com/14863743/115953616-7c4f4280-a4e4-11eb-95c0-add80b1d41bd.png) | ![The addon size analyzer](https://user-images.githubusercontent.com/14863743/115953801-845bb200-a4e5-11eb-8fc2-8b142f2be237.png) |

The screenshots show version 2.0.0, so some details have changed.

### What this fork adds

* Publish several addons at once: up to three at the same time, and the others wait for their turn in a queue
* Follow the progress of each upload, with the amount of data that Steam has processed
* Write the description of a new addon before publishing it
* See which addons have changed on your computer since you published them, starting from version 3.3.0
* Drop a folder on the window to publish it, or GMA files to extract them
* Ignore files for a single addon, and not only for all of them
* Get a warning about uncompressed textures, with the space you would save
* Get a warning when a downloaded addon contains files that the Workshop doesn't allow, such as programs
* See the size of each folder of an addon
* Use the app with the keyboard
* Update an addon from the command line
* Install from a `.deb` or `.rpm` package, with an AppImage, or with `makepkg` on Arch Linux
* Use the app in Japanese
* Many fixes: for example, a full disk no longer publishes a truncated addon

### Performance

Compared with 3.0.0, the original version this fork started from, and with gmad, the tool that comes with Garry's Mod:

| | gmad | 3.0.0 | 3.2.1 | 3.2.2 | 3.3.0 |
|---|---|---|---|---|---|
| Pack a 216 MB addon (981 files) | 1.84 s | 0.31 s | 0.32 s | **0.24 s** | **0.23 s** |
| Memory used to pack it | 210 MB | 249 MB | 71 MB | **65 MB** | **64 MB** |
| Pack 400 MB of textures (100 files) | 3.09 s | 0.40 s | 0.31 s | **0.24 s** | **0.23 s** |
| Memory used to pack them | 389 MB | 424 MB | 107 MB | **92 MB** | **92 MB** |
| Pack 4,000 small scripts (16 MB) | 0.43 s | 0.09 s | 0.11 s | 0.09 s | 0.09 s |
| Extract the 216 MB addon | 0.38 s | 0.19 s | 0.19 s | 0.20 s | 0.19 s |
| Decompress three old-format downloads (294 MB) | – | 3.9 s | 5.7 s | 5.6 s | **3.5 s** |
| Receive a list of 3,000 addons in the interface | – | 17 ms | **11 ms** | **10 ms** | 14 ms |
| Receive a list of 50 addons in the interface | – | 4.3 ms | 4.2 ms | 4.2 ms | **1.6 ms** |
| Open the app | – | 1.1 s | 1.2 s | 1.2 s | 1.2 s |
| Open the app when Garry's Mod isn't found | – | 4.3 s | 4.2 s | 4.3 s | **1.3 s** |
| Memory used by the open app | – | **238 MB** | 247 MB | 249 MB | 251 MB |
| Checksum at the end of the GMA | Correct | Wrong | Correct | Correct | Correct |
| The Linux ZIP starts on Ubuntu 24.04 and Fedora 43 | – | No, it needs glibc 2.43 and ICU 78 | Yes | Yes | Yes |

These are median times on a laptop with 2 cores (Intel Core i7-7500U) and an NVMe drive, plugged in, on Fedora 43. The files to pack or extract weren't in the disk cache. The list of files that the Workshop allows, which the app downloads when it starts, was already loaded. The app was opened without Steam, on a virtual screen in Ubuntu 24.04, and 3.0.0 without the WebKitGTK of its ZIP, which prevents it from starting there. The time to open it ends when its page is displayed. Windows and macOS weren't measured.

gmad was measured later on the same day, on the same addons, in turns with 3.3.0, which gave the same results as before within 0.02 s. The time of gmad includes its start, which takes 2 ms. A dash means that gmad doesn't do it, or that it wasn't measured.

Up to 3.2.2, the app waited 3 seconds for Steam before it opened its window, if Steam wasn't running and Garry's Mod wasn't found. 3.3.0 doesn't wait.

Decompression is slower in 3.2.1 and 3.2.2 because they include their own copy of liblzma, which is older than the one of Fedora. Since 3.3.0, the app uses the one of the system on Linux, except in the AppImage.

The lists of addons are timed from the request of the interface until it has the whole list. Since 3.3.0, they go through Tauri instead of a local WebSocket: short lists arrive sooner, and very long ones a little later.

## Installation

You need Steam, with an account that owns Garry's Mod. Download the file for your system from the [latest release](https://github.com/Augaton/gmpublisher/releases/latest).

### Windows

Run the `.msi` file. It also lets you extract `.gma` files by opening them.

### macOS

Extract `gmpublisher_macOS.app.zip` and open `gmpublisher.app`. It works on Intel and Apple silicon. The app isn't signed by an identified developer, so macOS may block it the first time: you can allow it in **System Settings > Privacy & Security**.

### Linux

Run the command for your distribution in your download folder. It also installs the dependencies.

**Fedora**

```sh
sudo dnf install ./gmpublisher-*.x86_64.rpm
```

**Debian 12 or later, Ubuntu 22.04 or later**

```sh
sudo apt install ./gmpublisher_*_amd64.deb
```

**Arch Linux**

Build the package with `makepkg`. You need the `base-devel` package. Run the same commands to update.

```sh
curl -LO https://github.com/Augaton/gmpublisher/raw/master/PKGBUILD
makepkg -si
```

**Other distributions**

Run the AppImage, which contains what it needs except glibc 2.35 or later:

```sh
chmod +x gmpublisher_*.AppImage
./gmpublisher_*.AppImage
```

You can also extract `gmpublisher_linux64.zip` and run `gmpublisher`, with GTK 3 and WebKitGTK 4.1 from your distribution.

## Command line

Update one of your addons:

```sh
gmpublisher --update 123456789 --in path/to/addon --changes "Fixed a bug" --icon path/to/icon.png
```

* The number is at the end of the address of the addon's Workshop page.
* `--changes` and `--icon` are optional. The title, description, type and tags of the addon don't change.
* Steam has to be running, with the account that owns the addon.
* The files to ignore are those chosen in the app, in the settings and for this addon.

Extract a GMA file, by default to the temporary folder:

```sh
gmpublisher --extract path/to/addon.gma --out path/to/folder
```

The exit code is 0 if it worked, and 1 or 2 otherwise.

On Windows, use the path to `gmpublisher.exe`. A `.bat` script waits for it to finish, but PowerShell doesn't unless you use `Start-Process -Wait`. On macOS, the program is `gmpublisher.app/Contents/MacOS/gmpublisher`. With the AppImage, use the path to its file.

## Help

* **Tutorials**, made for the original version: [the fastest way to upload an addon](https://youtu.be/_syLXTFXmgM) by DanFMN, and [a guide in Russian](https://youtu.be/ldjHm85AnYk) by DarkFated.
* **Problems**: [open an issue](https://github.com/Augaton/gmpublisher/issues) and attach `stdout.log` and `stderr.log`. By default, they are in `%temp%\gmpublisher\logs` on Windows, `$TMPDIR/gmpublisher/logs` on macOS and `/tmp/gmpublisher/logs` on Linux.

## Translations

The app is available in English, Chinese (Simplified), Dutch, French, German, Japanese, Korean, Polish, Portuguese (Brazil), Russian, Spanish, Turkish and Ukrainian.

To add a language, copy [`i18n/en.json`](i18n/en.json) to a file named after the code of the language, such as `it.json`, and translate its texts. The app finds the new file by itself when it is built. Texts missing from a translation are shown in English.

## Development

gmpublisher is a [Tauri](https://tauri.app/) app: the backend is in Rust, in [`src-tauri`](src-tauri), and the interface is in Svelte, in [`app`](app). It talks to Steam with [steamworks-rs](https://crates.io/crates/steamworks).

You need [Rust](https://rustup.rs/), [Node.js](https://nodejs.org/) 22 and the [system dependencies of Tauri](https://tauri.app/start/prerequisites/).

```sh
npm install
npm run tauri dev    # run the app and reload it after each change
npm run tauri build  # build the app and its packages
```

To run the tests on Linux:

```sh
npm run build
cd src-tauri
LD_LIBRARY_PATH="$PWD/lib/steam_api/redistributable_bin/linux64" cargo test
```

On Windows, add `src-tauri\lib\steam_api\redistributable_bin\win64` to your `PATH` instead.

## Credits and license

gmpublisher was created by [William Venner](https://github.com/WilliamVenner), who also makes [GLua Enhanced](https://github.com/WilliamVenner/vscode-glua-enhanced) for VS Code. Thanks to everyone who contributed code and translations.

It is distributed under the [GPL-3.0 license](LICENSE).

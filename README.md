## Overview

Kazeta Creator is an application, with a window and a command line, that builds known good packages for Kazeta: a game in a single self-contained `.kzp` file. Written to an SD card or another drive, a package makes a Kazeta cart. It can source data from Steam game directories, or from files downloaded from Itch, Humble, GOG, and elsewhere.

Kazeta Creator cannot build packages for arbitrary games. Each game needs a recipe: those that come with it are in the `contentdb.yaml` file, and you can [create your own](#create-a-recipe).

The goal of this software is to allow the Kazeta community to share packages without resorting to copyright infringement. The community can safely share recipes for building the packages instead.

The built packages are checked against a known good checksum, so everyone can play identical, well tested, packages. By extension, this also acts as a compatibility list and a way for the community to share their hard work and make it easier for others to get their favourite games working on Kazeta.

NOTE: The self-contained `.kzp` package format is not supported in the current stable Kazeta release. You must upgrade to the in-development 2026.0 release.

## Installation

Download the AppImage from the [releases](https://github.com/kazetaos/kazeta-creator/releases), make it executable and run it. It has everything that's needed to build packages, on any 64-bit x86 Linux distribution from about 2022 on (glibc 2.34). At every start it gets the latest recipes from this repository; without a connection it uses those it got before, or the ones it came with.

These parts of the system are only needed for some things:
 - 32-bit glibc (`glibc.i686`, `lib32-glibc`, `libc6-i386`), to download Steam games with Valve's `steamcmd`
 - `python3`, for Epic games and a few recipes
 - UDisks2, to write to SD cards and other drives; flashing asks for your password
 - polkit (`pkexec`), to build DLC packages
 - an installation of Kazeta (dev build), to play packages on this computer

`steamcmd`, `legendary` (Epic) and `nile` (Amazon) are downloaded when they're first needed. If [Heroic](https://heroicgameslauncher.com) is installed, its copies and sign-ins are used.

In the rest of this document, replace `./kazeta-creator` with the AppImage. It keeps its working files in `~/.local/share/kazeta-creator/work`.


### Running from the repository
This gets you the latest recipes, and is the way to work on them. It needs [Rust](https://rustup.rs) 1.95 or later with a C compiler, and these programs: `mkfs.erofs` (erofs-utils), `magick` (ImageMagick 7), `7z`, `innoextract`, `cabextract`, `unzip`, `tar`, `gzip`, `bzip2`, `xz`, `zstd` and `python3`. If one that a recipe needs is missing, building its package stops right away and tells which.

The AppImage can also be used instead: started in a copy of the repository, or with `KAZETA_CREATOR_DIR` set to one, it takes the recipes from there.


### Building the AppImage and Flatpak
`packaging/build.sh <version>` makes the AppImage in `ui/target/packaging`; it needs podman or docker. `packaging/flatpak.sh <version>` then makes a Flatpak from the same files. Pushing a tag like `v1.2.3` makes GitHub build the AppImage and add it to the release of that name.


## Usage

Run the AppImage, or `./kazeta-creator` from this directory, which builds the program first when needed. It opens the window. With it you can:
 - sign in to Steam, GOG, Epic, Amazon and itch.io, and list the games you own there
 - see which games have recipes, or list only those (`Has recipe`)
 - create recipes of your own for games without one (`Create recipe` in a game's details), and list only those (`Custom recipe`)
 - download a game's files and build its package; one that differs from the recipe's tested package, or whose recipe has no checksum, is marked as not verified
 - play a package on this computer, if Kazeta is installed (`Play` in the `Packages` tab)
 - delete packages and runtimes (`Packages` and `Runtimes` list them), and the files downloaded to build them (`Files`)
 - copy packages to SD cards and other drives (with the runtime they need; in the top level, or in `kazeta/content` and `kazeta/runtimes` if the drive has a `kazeta/content` directory), or flash a package over a whole drive (only games that don't need a runtime, and no DLC)
 - burn packages to CDs, DVDs and Blu-ray discs, with the runtime they need and the game's DLC (nothing can be added to a disc later). This needs `xorriso`, which the AppImage and Flatpak bring, and is only offered when a disc burner is connected
 - list what was written to which card, drive or disc (`Carts`), and which of those packages are outdated. Carts are known by their UUID, and `Check a cart…` adds those written before
 - check the packages on a drive for damage. Older versions of a package are recognized too, and you're told that a newer one can be built

With arguments, it does the same on the command line (`./kazeta-creator --help` lists everything):

```
./kazeta-creator recipes                    # list the recipes, with their ids
./kazeta-creator login gog                  # sign in to a store: gog, itch, epic, amazon, or steam <user>
./kazeta-creator library --new gog          # list the games you own, here those without a recipe
./kazeta-creator build celeste:itch:linux   # download a game's files if needed, and build its package
./kazeta-creator build -o . balatro         # put the package in this directory
./kazeta-creator download sea-of-stars      # only download the files
./kazeta-creator files balatro              # list the files in a package that was built
./kazeta-creator files setup_game.exe       # or in an installer or archive
```

An id is `<game>:<store>:<platform>`. The store and platform can be left out if only one recipe has the id. Recipes of your own end with `:local`.

Packages are kept in `~/.local/share/kazeta/content`, and runtimes in `~/.local/share/kazeta/runtimes`. Packages and runtimes in this directory are found as well.


### Files
Games are downloaded to `~/.local/share/kazeta-creator/sources`, apart from those of Steam and Heroic. What recipes take from elsewhere on the web (engines, patches, icons) is kept there too, in `web`. A package can then be built again without downloading anything. `Files` in the window lists both by game, with their sizes, and can delete them, for example once their package is built.

Files in your `Downloads` directory and games already installed by Steam or Heroic are used as well, so they aren't downloaded again; they're never changed. Games on CD or DVD are read from the disc: building the package asks for it if it isn't in the drive, and keeps what it read in `disc` there. Files from other stores, such as Humble, have to be downloaded to `Downloads` by hand. Make sure to get the right version of the game, Linux or Windows, as indicated by the id.

Other directories can be set in `~/.config/kazeta-creator/settings.yaml`:

```yaml
sources_dir: /mnt/big/sources   # where files are downloaded to
files_dirs:                      # where to look for files besides ~/Downloads
  - /mnt/big/installers
steam_dir: ~/.steam/steam/steamapps/common
heroic_dir: ~/Games/Heroic
```


### Create a recipe
A recipe tells where a game's files come from and how to start it. Your own recipes are files in `~/.config/kazeta-creator/recipes`, and are used in addition to those in `contentdb.yaml`.

1. Select a game without a recipe in the window and click `Create recipe`. This writes a file with what's known of the game, and opens it in your text editor.
2. For GOG and itch.io, check `uri`: it has the name of the file to download. If the store offers several, such as other languages or versions, one was chosen. If the store couldn't be asked, it's a placeholder such as `placeholder-installer.exe`. `Fetch files` fails with a wrong name, and tells which files there are.
3. Get the game's files, with `Fetch files`, and look for the program that starts the game. `Show files` shows them in your file manager. For installers and archives, `Installer contents…` or `Archive contents…` lists what's in them.
4. Fill in `exec`, save the file and go back to the window, which reads it again. A mistake in the file is shown at the top. `Delete recipe…` deletes the file, and if you want, what was downloaded for it and the packages built with it.
5. Build the package and play it. Without a checksum in the recipe, it's shown as not verified.

This is a complete recipe:

```yaml
 - name: "My Game"
   id: my-game
   provider: steam
   platform: windows
   runtime: windows
   exec: '"My Game.exe" -fullscreen'
   sources:
     - uri: "https://example.com/my-game.ico"
       include: 0
       destination: org.kazeta.icon.png
     - uri: "steam://My Game"
       exclude:
         - _CommonRedist
         - "*.pdb"
```

 - `id`: only lower case letters, digits and `-`. Kazeta names the game's save data by it, so don't change it later
 - `provider`: the store, such as `steam`, `gog`, `epic`, `amazon`, `itch` or `humble`
 - `platform`: `windows`, `linux` or `classic-mac` (Macs before Mac OS X, not macOS), for the version of the game to use
 - `runtime`: `windows` for Windows games, `none` for Linux games
 - `exec`: the command that starts the game, from the top directory of its files. Names with spaces need quotes of their own, as above
 - `path`: the directory to start it in, if it isn't the top one
 - `env`: environment variables, such as `{LD_LIBRARY_PATH: lib}`
 - `steam_app_id`: writes the game's Steam id to `steam_appid.txt`, which some games need to start without Steam
 - `post`: a shell script that changes the files before the package is made
 - `xxh3sum`: the start of the package's checksum is in its name, and the window shows all of it. Add it once the game works, to tell whether a later build is the same

Each of the `sources` adds files:
 - `uri`: `steam://`, `epic://` or `amazon://` with the name of the game's directory; `file://` with the name of a file that's downloaded from GOG or itch.io, or that you put in `Downloads`; or a web address
 - `xxh3sum`: the checksum of a file, to notice when it's another version
 - `include`, `exclude`: which files to take, all without them. For an icon (`.ico`), `include` is the number of the image in it
 - `destination`: where to put them: a directory if it ends with `/`, else the file's new name

`base: <id>` starts from another recipe, for example to change one in `contentdb.yaml`: only what differs has to be written, and `sources` are added to its own. There are many examples of all of this in [`contentdb.yaml`](contentdb.yaml).

Games that need a store's program to run, or have other copy protection, can't be made into packages. A recipe's `post` runs commands on your computer, so read recipes from others before you use them.

If your recipe works, share it: open a pull request that adds it to `contentdb.yaml`, or an [issue](https://github.com/kazetaos/kazeta-creator/issues) with the file.


### Create a DLC package
DLC is built the same way, with `./kazeta-creator build <dlc id>`. It goes on top of its base game's package, which is built first if it isn't there (this mounts the base game, so the system asks for your password). Put the DLC package on the same media as the base game, or any other inserted media, and Kazeta plays the two together.

Warcraft III needs your own CD key. It goes in a small package of its own, "Warcraft III: Reign of Chaos CD key" (`./kazeta-creator build warcraft-iii-key`), which asks for the key when it's built and has to be on the same drive as the game. The key isn't kept anywhere else. The Frozen Throne needs both keys: its own goes in "Warcraft III: The Frozen Throne CD key" (`warcraft-iii-frozen-throne-key`), and without it the expansion starts as Reign of Chaos.

Some Steam games already have the content of DLC in their own files. Their packages keep paid DLC locked, so a game can show less than you own: without its upgrade, Ultra Street Fighter IV is Super Street Fighter IV. DLC that is free for everyone is unlocked if the recipe lists it (`free_dlc`). For recipes that list paid DLC (`steam_dlc`), "My DLC" next to the game, or `./kazeta-creator build --dlc <game id>`, builds a small package that unlocks the DLC your Steam account owns. Rebuild it after buying more, and replace the old one on the drive.


### Compare a package with its old checksum
Packages are built reproducibly across machines since commit d300ea5, which changed every package's checksum. `./kazeta-creator build --legacy <id>` builds the image the way it was built before (with extended attributes and the builder's owner), so it can be compared with the checksum recorded before that change. Once it matches, the game's content hasn't changed, and the recipe's `xxh3sum` can be updated to the checksum of a normal build.


## Future work
 - Documenting all of the recipe format
 - Add the ability to burn packages to CD/DVDs
 - Create a static webpage to list details of all available packages on the Kazeta website
 - Add support for running Kazeta Creator on Windows (the program already compiles for it) for those that do not use Linux

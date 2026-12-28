## Overview

Kazeta Creator is an application, with a window and a command line, that can generate known good self-contained Kazeta cartridges in the `.kzp` format. It can source data from Steam game directories, or from game files downloaded from Itch, Humble, GOG, and elsewhere.

Kazeta Creator cannot generate carts for arbitrary games. Each game must have its details specified in the `contentdb.yaml` file.

The goal of this software is to allow the Kazeta community to share carts without resorting to copyright infringement. The community can safely share recipes for generating the carts instead.

The generated carts are checked against a known good hash, so everyone can play identical, well tested, carts. By extension, this also acts as a compatibility list and a way for the community to share their hard work and make it easier for others to get their favourite games working on Kazeta.

NOTE: The self-contained `.kzp` cart format is not supported in the current stable Kazeta release. You must upgrade to the in-development 2026.0 release.

## Installation

Download the AppImage from the [releases](https://github.com/kazetaos/kazeta-creator/releases), make it executable and run it. It has everything that's needed to make carts, on any 64-bit x86 Linux distribution from about 2022 on (glibc 2.34). At every start it gets the latest recipes from this repository; without a connection it uses those it got before, or the ones it came with.

These parts of the system are only needed for some things:
 - 32-bit glibc (`glibc.i686`, `lib32-glibc`, `libc6-i386`), to download Steam games with Valve's `steamcmd`
 - `python3`, for Epic games and a few recipes
 - UDisks2, to write to SD cards and other drives; flashing asks for your password
 - polkit (`pkexec`), to make DLC carts
 - an installation of Kazeta (dev build), to play carts on this computer

`steamcmd`, `legendary` (Epic) and `nile` (Amazon) are downloaded when they're first needed. If [Heroic](https://heroicgameslauncher.com) is installed, its copies and sign-ins are used.

In the rest of this document, replace `./kazeta-creator` with the AppImage. It keeps its working files in `~/.local/share/kazeta-creator/work`.


### Running from the repository
This gets you the latest recipes, and is the way to work on them. It needs [Rust](https://rustup.rs) 1.95 or later with a C compiler, and these programs: `mkfs.erofs` (erofs-utils), `magick` (ImageMagick 7), `7z`, `innoextract`, `cabextract`, `unzip`, `tar`, `gzip`, `bzip2`, `xz`, `zstd` and `python3`. If one that a recipe needs is missing, making its cart stops right away and tells which.

The AppImage can also be used instead: started in a copy of the repository, or with `KAZETA_CREATOR_DIR` set to one, it takes the recipes from there.


### Building the AppImage and Flatpak
`packaging/build.sh <version>` makes the AppImage in `ui/target/packaging`; it needs podman or docker. `packaging/flatpak.sh <version>` then makes a Flatpak from the same files. Pushing a tag like `v1.2.3` makes GitHub build the AppImage and add it to the release of that name.


## Usage

Run the AppImage, or `./kazeta-creator` from this directory, which builds the program first when needed. It opens the window. With it you can:
 - sign in to Steam, GOG, Epic, Amazon and itch.io, and list the games you own there
 - see which games have recipes, or list only those
 - download a game's files and make its cart; one that differs from the recipe's tested cart, or whose recipe has no hash, is marked as not verified
 - play a cart on this computer, if Kazeta is installed (`Play` in a game's details)
 - delete carts it made, and the files downloaded to make them (`Source files`)
 - copy carts to SD cards and other drives (with the runtime they need; in the top level, or in `kazeta/content` and `kazeta/runtimes` if the drive has a `kazeta/content` directory), or flash a cart over a whole drive (only games that don't need a runtime, and no DLC)
 - list what was written to which card or drive (`On media`), and which of those carts are outdated. Drives are known by their UUID, and `Verify media…` adds those written before
 - verify the carts on a drive: whether they're still what was written, or damaged

With arguments, it does the same on the command line (`./kazeta-creator --help` lists everything):

```
./kazeta-creator recipes                    # list the recipes, with their ids
./kazeta-creator login gog                  # sign in to a store: gog, itch, epic, amazon, or steam <user>
./kazeta-creator library --new gog          # list the games you own, here those without a recipe
./kazeta-creator make celeste:itch:linux    # download a game's files if needed, and make its cart
./kazeta-creator make -o . balatro          # put the cart in this directory
./kazeta-creator download sea-of-stars      # only download the files
./kazeta-creator files balatro              # list the files in a cart that was made
```

An id is `<game>:<store>:<platform>`. The store and platform can be left out if only one recipe has the id.

Carts are kept in `~/.local/share/kazeta/content`, and runtimes are taken from `~/.local/share/kazeta/runtimes`. Carts and runtimes in this directory are found as well.


### Game files
Games are downloaded to `~/.local/share/kazeta-creator/sources`, apart from those of Steam and Heroic. What recipes take from elsewhere on the web (engines, patches, icons) is kept there too, in `web`. A cart can then be made again without downloading anything. `Source files` in the window lists both by game, with their sizes, and can delete them, for example once their cart is made.

Files in your `Downloads` directory and games already installed by Steam or Heroic are used as well, so they aren't downloaded again; they're never changed. Games on CD or DVD are read from the disc: making the cart asks for it if it isn't in the drive, and keeps what it read in `disc` there. Files from other stores, such as Humble, have to be downloaded to `Downloads` by hand. Make sure to get the right version of the game, Linux or Windows, as indicated by the id.

Other directories can be set in `~/.config/kazeta-creator/settings.yaml`:

```yaml
sources_dir: /mnt/big/sources   # where files are downloaded to
files_dirs:                      # where to look for files besides ~/Downloads
  - /mnt/big/installers
steam_dir: ~/.steam/steam/steamapps/common
heroic_dir: ~/Games/Heroic
```


### Create a DLC cart
DLC is made the same way, with `./kazeta-creator make <dlc id>`. It's built on top of its base game's cart, which is made first if it isn't there (this mounts the base game, so the system asks for your password). Put the DLC cart on the same media as the base game, or any other inserted media, and Kazeta plays the two together.

Warcraft III needs your own CD key. It goes in a small cart of its own, "Warcraft III: Reign of Chaos CD key" (`./kazeta-creator make warcraft-iii-key`), which asks for the key when it's made and has to be on the same drive as the game. The key isn't kept anywhere else. The Frozen Throne needs both keys: its own goes in "Warcraft III: The Frozen Throne CD key" (`warcraft-iii-frozen-throne-key`), and without it the expansion starts as Reign of Chaos.

Some Steam games already have the content of DLC in their own files. Their carts keep paid DLC locked, so a game can show less than you own: without its upgrade, Ultra Street Fighter IV is Super Street Fighter IV. DLC that is free for everyone is unlocked if the recipe lists it (`free_dlc`). For recipes that list paid DLC (`steam_dlc`), "My DLC" next to the game, or `./kazeta-creator make --dlc <game id>`, makes a small cart that unlocks the DLC your Steam account owns. Make it again after buying more, and replace the old one on the drive.


### Check a cart against its old hash
Carts are built reproducibly across machines since commit d300ea5, which changed every cart's hash. `./kazeta-creator make --legacy <id>` makes the image the way it was made before (with extended attributes and the builder's owner), so it can be checked against the hash recorded before that change. Once it matches, the game's content hasn't changed, and the recipe's `xxh3sum` can be updated to the hash of a normal build.


## Future work
 - Documenting the cart definition format
 - Add the ability to burn carts to CD/DVDs
 - Create a static webpage to list details of all available carts on the Kazeta website
 - Add support for running Kazeta Creator on Windows (the program already compiles for it) for those that do not use Linux

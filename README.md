## Overview

Kazeta Creator is an application, with a window and a command line, that can generate known good self-contained Kazeta cartridges in the `.kzp` format. It can source data from Steam game directories, or from game files downloaded from Itch, Humble, GOG, and elsewhere.

Kazeta Creator cannot generate carts for arbitrary games. Each game must have its details specified in the `contentdb.yaml` file.

The goal of this software is to allow the Kazeta community to share carts without resorting to copyright infringement. The community can safely share recipes for generating the carts instead.

The generated carts are checked against a known good hash, so everyone can play identical, well tested, carts. By extension, this also acts as a compatibility list and a way for the community to share their hard work and make it easier for others to get their favourite games working on Kazeta.

NOTE: The self-contained `.kzp` cart format is not supported in the current stable Kazeta release. You must upgrade to the in-development 2026.0 release.

## Requirements

 - A Linux OS to run Kazeta Creator on
 - An installation of Kazeta (dev build) to run the resulting carts
 - [Rust](https://rustup.rs), to build Kazeta Creator
 - These command line tools, which may need to be installed:
   - mkfs.erofs
   - curl
   - tar
   - unzip
   - 7z
   - innoextract
   - cabextract
   - magick (ImageMagick)
   - Python 3.x (for a few recipes)

Epic and Amazon games are downloaded with the tools that come with [Heroic](https://heroicgameslauncher.com) (or `legendary` and `nile`), Steam games with Valve's `steamcmd`, which is downloaded when needed. Drives are found and written through UDisks2, which most desktop Linux distributions have; flashing asks for your password.


## Usage

Run `./kazeta-creator` from this directory. It builds the program first when needed, then opens the window. With it you can:
 - sign in to Steam, GOG, Epic, Amazon and itch.io, and list the games you own there
 - see which games have recipes, or list only those
 - download a game's files and make its cart; one that differs from the recipe's tested cart, or whose recipe has no hash, is marked as not verified
 - play a cart on this computer, if Kazeta is installed (`Play` in a game's details)
 - delete carts it made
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
```

An id is `<game>:<store>:<platform>`. The store and platform can be left out if only one recipe has the id.

Carts are kept in `~/.local/share/kazeta/content`, and runtimes are taken from `~/.local/share/kazeta/runtimes`. Carts and runtimes in this directory are found as well.


### Game files
Games are downloaded to `~/.local/share/kazeta-creator/games`, apart from those of Steam and Heroic. They can be deleted once their cart is made.

Files in your `Downloads` directory and games already installed by Steam or Heroic are used as well, so they aren't downloaded again; they're never changed. Files from other stores, such as Humble, have to be downloaded to `Downloads` by hand. Make sure to get the right version of the game, Linux or Windows, as indicated by the id.

Other directories can be set in `~/.config/kazeta-creator/settings.yaml`:

```yaml
games_dir: /mnt/big/games   # where games are downloaded to
files_dir: ~/Downloads
steam_dir: ~/.steam/steam/steamapps/common
heroic_dir: ~/Games/Heroic
```


### Create a DLC cart
DLC is made the same way, with `./kazeta-creator make <dlc id>`. It's built on top of its base game's cart, which is made first if it isn't there (this mounts the base game, so the system asks for your password). Put the DLC cart on the same media as the base game, or any other inserted media, and Kazeta plays the two together.

Some Steam games already have the content of DLC in their own files. Their carts keep paid DLC locked, so a game can show less than you own: without its upgrade, Ultra Street Fighter IV is Super Street Fighter IV. DLC that is free for everyone is unlocked if the recipe lists it (`free_dlc`). For recipes that list paid DLC (`steam_dlc`), "My DLC" next to the game, or `./kazeta-creator make --dlc <game id>`, makes a small cart that unlocks the DLC your Steam account owns. Make it again after buying more, and replace the old one on the drive.


### Check a cart against its old hash
Carts are built reproducibly across machines since commit d300ea5, which changed every cart's hash. `./kazeta-creator make --legacy <id>` makes the image the way it was made before (with extended attributes and the builder's owner), so it can be checked against the hash recorded before that change. Once it matches, the game's content hasn't changed, and the recipe's `xxh3sum` can be updated to the hash of a normal build.


## Future work
 - Documenting the cart definition format
 - Add the ability to burn carts to CD/DVDs
 - Create a static webpage to list details of all available carts on the Kazeta website
 - Add support for running Kazeta Creator on Windows (the program already compiles for it) for those that do not use Linux

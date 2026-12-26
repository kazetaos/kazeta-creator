## Overview

Kazeta Creator is a command line application that can generate known good self-contained Kazeta cartridges in the `.kzp` format. It can source data from Steam game directories, or from game files downloaded from Itch, Humble, GOG, and elsewhere.

Kazeta Creator cannot generate carts for arbitrary games. Each game must have its details specified in the `contentdb.yaml` file.

The goal of this software is to allow the Kazeta community to share carts without resorting to copyright infringement. The community can safely share recipes for generating the carts instead.

The generated carts are checked against a known good hash, so everyone can play identical, well tested, carts. By extension, this also acts as a compatibility list and a way for the community to share their hard work and make it easier for others to get their favourite games working on Kazeta.

NOTE: The self-contained `.kzp` cart format is not supported in the current stable Kazeta release. You must upgrade to the in-development 2026.0 release.

## Requirements

 - A Linux OS to run Kazeta Creator on
 - An installation of Kazeta (dev build) to run the resulting carts
 - Python 3.x
 - The script uses the following command line tools which may need to be installed:
   - mkfs.erofs
   - xxh3sum
   - curl
   - unzip
   - innoextract
   - cabextract
   - magick (ImageMagick)


## Graphical interface

`ui/` has a graphical interface for Kazeta Creator, written in Rust. With it you can:
 - sign in to Steam, GOG, Epic, Amazon and itch.io, and list the games you own there
 - see which games have recipes, or list only those
 - download a game's files and make its cart; one that differs from the recipe's tested cart, or whose recipe has no hash, is marked as not verified
 - delete carts it made
 - copy carts to SD cards and other drives (with the runtime they need), or flash a cart over a whole drive
 - verify the carts on a drive: whether they're still what was written, or damaged

Install [Rust](https://rustup.rs), then run it from this directory:

```
cargo run --release --manifest-path ui/Cargo.toml
```

Carts are kept in `~/.local/share/kazeta/content`, and runtimes are taken from `~/.local/share/kazeta/runtimes`. Carts and runtimes in this directory are found as well.

It runs `kazeta-creator`, so it needs the same programs. Epic and Amazon games are downloaded with the tools that come with [Heroic](https://heroicgameslauncher.com) (or `legendary` and `nile`), Steam games with Valve's `steamcmd`, which is downloaded when needed. Drives are found and written through UDisks2, which most desktop Linux distributions have; flashing asks for your password.


## Usage

### List available content
To list all available content, run `./kazeta-creator` with no arguments.

The format is the name of the content, followed by its id.

Example output:

```
Balatro | balatro:steam:windows
Celeste | celeste:itch:linux
Mina the Hollower | mina-the-hollower:humble:linux
Mina the Hollower | mina-the-hollower:steam:linux
Sea of Stars | sea-of-stars:gog:windows
A Short Hike | a-short-hike:gog:linux
Xeno Crisis | xeno-crisis:gog:linux
```


### Create a cart
To create a cart, you must first download the required files. Download the files from the indicated provider and for the indicated platform.

For Steam games, you must install the game through Steam.
For other providers, you must download the game files from the provider's website.
Kazeta Creator looks for files in your `Downloads` directory.

Make sure you download or install the correct version of the game, Linux or Windows, as indicated by the id.

Once you have downloaded the required files, run the Kazeta Creator script and pass the cart's id as the first and only argument. You can omit the provider and platform parts of the id if the content is available for only a single provider and platform.

For example, to generate a cart for Balatro, you can run:
 - `./kazeta-creator balatro`

To generate a cart for Mina the Hollower from Humble:
 - `./kazeta-creator mina-the-hollower:humble`

To generate a cart for Mina the Hollower from Steam:
 - `./kazeta-creator mina-the-hollower:steam`


### Create a DLC cart
DLC is built the same way, with `./kazeta-creator <dlc id>`. Build the base game's cart first: Kazeta Creator looks for it in the current directory and checks its hash, then builds the DLC on top of it (this mounts the base game, so it asks for your sudo password). Put the DLC cart on the same media as the base game, or any other inserted media, and Kazeta plays the two together.


### Check a cart against its old hash
Carts are built reproducibly across machines since commit d300ea5, which changed every cart's hash. `./kazeta-creator <id> --legacy` makes the image the way it was made before (with extended attributes and the builder's owner), so it can be checked against the hash recorded before that change. Once it matches, the game's content hasn't changed, and the recipe's `xxh3sum` can be updated to the hash of a normal build.


## Future work
 - Documenting the cart definition format
 - Add the ability to burn carts to CD/DVDs
 - Create a static webpage to list details of all available carts on the Kazeta website
 - Add support for running Kazeta Creator on Windows (the UI already builds for it) for those that do not use Linux

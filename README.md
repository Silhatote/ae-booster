# AE Booster

*Português: [README.pt-BR.md](README.pt-BR.md)*

If you have installed **Another Eden** on Steam, you know its first download: the game sits at 0.00%
for ages, and there is no telling whether it is stuck. AE Booster is a small Windows program that
speeds that download up and shows how much of it is really done. Later, while you play, it also
shortens the wait each time the game says "Connecting...".

![AE Booster during the first download](docs/screenshots/boost.png)

## What it's for

Another Eden's first download is made of tens of thousands of tiny files, and the game waits about a
second for almost every one of them. AE Booster asks for the same files a little before the game does,
so they are ready when it gets there. In the first real download, the game went from 7 files per second
to more than 70.

Meanwhile, the game's own counter barely moves from 0.00%. AE Booster counts what has already reached
your PC and shows the real progress, with the time left.

It helps after the download too. Whenever you open a screen that says "Connecting...", the game starts
a connection from scratch. AE Booster keeps a few of them open and waiting, which took one of those
screens from 2.4 to 1.9 seconds. When part of the route to the server is failing, it looks for a way
that works. All of this needs a quick setup on Steam, just once, and the window shows you how.

And, if you want, it mutes the game while you use another window.

## What kind of program it is

It is a helper that runs next to the game. It is neither a mod nor a cheat: it doesn't change the
game's files, doesn't touch its memory and gives you no advantage in it. It doesn't read your account
either, and what the game and its server say to each other stays encrypted.

It is free, without ads or sign-ups, and normally asks for no administrator rights. It talks only to
the game's servers and, once a day, to GitHub, to see whether there is a new version (you can turn that
off). It runs on Windows, with the Steam version of the game.

## Getting it

Download the installer from the [releases](https://github.com/Silhatote/ae-booster/releases) and open
it. It finds the game by itself. The program isn't signed, so Windows may show a blue warning: click
*More info*, then *Run anyway*.

## Credits

Made by Oz Vessalius ([@Silhatote](https://github.com/Silhatote)).

The characters and the icon are Another Eden artwork, enlarged and completed with AI. They belong to
WFS and the artists, and this project's [MIT license](LICENSE) doesn't cover them. The waves were made
with AI.

This is an unofficial fan project, not affiliated with or endorsed by WFS. Another Eden is a trademark
of WFS. Use it at your own risk.

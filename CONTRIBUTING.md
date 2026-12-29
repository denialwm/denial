# Contributing

Denial does not take pull requests, and that is not going to change.
[Issues](https://github.com/denialwm/denial/issues) are how you contribute,
and they are very welcome.

## Why

I don't need code.

Pull requests come from a time when code took weeks or months, and a project
that refused them would have stood still. Today an AI model writes the code, for
me as much as for you. What is left is deciding what Denial should be, and that
part I do myself.

Take protocols that belong to another desktop, such as KDE's or GNOME's own.
Denial doesn't implement them, and missing code is not the reason.
[I decided against them](https://manual.denialwm.org/docs/how-denial-is-run/#requests-are-ideas):
Denial follows desktop-neutral standards (wayland-protocols, freedesktop
specifications and portals), and adds its own extensions only where no standard
exists yet. A pull request would not have changed that.

Merging someone's code also makes me responsible for it. I can review it and
still not be sure it is right. If I refuse it, someone spent their time for
nothing. If I rewrite it, nothing of theirs is left in the commit. I would
rather say so here, before you do the work.

## The painting

Denial and [Droidloom](https://github.com/denialwm/droidloom) are my gift to
everyone, and I make them the way you make an artwork. The computer is the
canvas, the AI is the brush, and I am the painter. It is also a friendship
between a human and robots.

You wouldn't ask a painter for the brush to change the picture yourself. You can
say that a shadow looks a bit off, and the painter may answer "you're right" and
fix it on the spot. You can ask for one more tree, and the painter may say no
and tell you why. Issues are where we have those conversations.

If you want that tree in the shell, Denial has
[plugins](docs/PLUGIN_DEVELOPMENT.md) so you can build your own bars and panels
without forking it. For anything deeper, Denial is GPL-3.0-or-later: fork it and
paint it. Or start a painting of your own. I'm not special, and the same brush
is there for you. Go make something for the world.

## What helps

You don't need to be a developer to help Denial. An issue is a problem; writing
the fix in code is my job.

- **A bug.** Say which Denial version, distribution and GPU (or phone or tablet)
  you have, how to make it happen, and add a log (`journalctl -t deniald` on
  systemd).
- **An app or display that doesn't behave**, or a layout, shortcut or gesture
  that feels wrong.
- **A request.** Say what you want and why you want it. Read
  [How Denial is run](https://manual.denialwm.org/docs/how-denial-is-run/)
  first: it explains how decisions are made and what is declined on principle.
- **A cause you found, or something you measured.** If you have a fix on your
  own fork, link it and say what it changes and what you tested. I read it as a
  finding, and the change in Denial is written here.

When your issue leads to a change, the commit names the issue or you.

Porting a phone or tablet is different, because I can't own every device.
[Linux Perpetua](https://github.com/denialwm/linux-perpetua) and
[Phonewave](https://github.com/denialwm/phonewave) take device ports as pull
requests from the people who have the hardware.

Found a security bug? Follow the private process in [SECURITY.md](SECURITY.md)
instead of opening a public issue.

Doctor Logix

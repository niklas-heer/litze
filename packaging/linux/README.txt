Litze @VERSION@ for Linux x86_64

Use Git and a graphical desktop with Vulkan, Wayland or X11, fontconfig
and xkbcommon. X11 sessions also need libxkbcommon-x11 (the
libxkbcommon-x11-0 package on Debian and Ubuntu). The published build
requires glibc 2.35 or newer.

Keep the two programs side by side. The desktop app
finds the command-line tool next to itself.

  litze           command-line tool
  litze-desktop   desktop app for reviewing parallel agent work

Run them from here, or put this folder on your PATH:

  ./litze --version
  ./litze-desktop

To add Litze to your application menu for your user only, run:

  ./install-menu-entry.sh

It writes one menu entry and one icon under ~/.local/share and changes
nothing else. Run it again after moving this folder. To remove them:

  ./install-menu-entry.sh --remove

Documentation: https://litze.nheer.io/docs/
LICENSE holds the Litze license. THIRD-PARTY-NOTICES.txt holds the
licenses of the libraries built into these programs.

# Backlog: Host X11 session

Size: medium, 2 to 3 weeks. Not built in the one-desktop work; see docs/design/occlumency-desktop.md.

The same window client on an X11 host (winit and softbuffer, already used by horcrux-viewer). Weaker guarantees: any X11 client can read the screen and synthesise input; the page has to say so.

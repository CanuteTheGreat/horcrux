# Backlog: Windows guests on the one desktop

Size: large, 6 to 8 weeks. Not built in the one-desktop work; see docs/design/occlumency-desktop.md.

A Windows agent using Windows.Graphics.Capture per window, input injection, a clipboard bridge and a signed installer, speaking the same messages as the Linux agent (design page, option B). RAIL stays the fallback for Windows guests that cannot run an agent. Needs a Windows licence decision and a stored Windows test image first.

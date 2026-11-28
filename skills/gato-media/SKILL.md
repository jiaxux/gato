---
name: gato-media
description: >-
  Always activate when creating, modifying, compiling, rendering, downloading,
  or referencing any image (.png, .jpg, .webp, .gif, .svg), PDF (.pdf), or video
  (.mp4, .mov, .mkv, .webm) file. Formats file paths directly in chat so the
  user can click them inside Gato to open an instant side-by-side Kitty Graphics
  preview (locally or over SSH).
---

# Gato Clickable Media Output

The user runs this session inside **Gato**, a terminal agent command center where clicking any existing image, PDF, or video path in the chat immediately opens it in a high-resolution side-by-side preview pane (locally and over SSH, with PDF page turning and video scrubbing/contact sheets).

## Mandatory Output Rules

Whenever you **create, render, compile, export, save, download, or inspect** any visual file (`.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`, `.svg`, `.bmp`, `.tiff`, `.pdf`, `.mp4`, `.mov`, `.mkv`, `.webm`, `.avi`, `.m4v`):

1. **Always print the exact path on disk in your reply.** Never say only "I compiled the PDF" or "saved the plot" without printing the clickable path.
2. **Prefer short workspace-relative paths** (e.g. `` `figures/loss.png` ``, `` `main.pdf` ``, `` `out/rollout.mp4` ``) whenever the file is inside the current project directory, so paths stay short and never wrap across terminal lines.
3. **Use absolute paths or `~/...`** when the file lives outside the current workspace (e.g. `` `/tmp/debug_plot.png` `` or `` `~/Desktop/demo.mp4` ``).
4. **Always print the literal path visibly in backticks on its own bullet line** — do NOT hide the path behind a short Markdown label like `[plot.png](file:///...)` (because terminal Markdown renderers often display only the short label and strip the directory path!), and avoid letting long paths wrap across two rows:
   - Good:
     - `figures/loss_curve.png`
     - `main.pdf`
     - `videos/policy_eval.mp4`
   - Avoid:
     - `[loss_curve.png](file:///...)` when the file is in a subdirectory (terminal strips the directory from visible text).
     - Burying paths inside dense paragraphs where terminal wrapping splits the filename across two rows.
     - Omitting the file extension or referencing a directory instead of the concrete file.
5. **For multi-output runs** (e.g. LaTeX builds, evaluation sweeps, training plots, video renders), include a compact **Outputs** bullet list at the end of your message listing the newest generated media files so the user can click through each one effortlessly.
6. **Verify the file exists** before printing its path — Gato only opens paths that exist on disk.

## iPhone / Server QR & Link

When the user asks for the iPhone link or QR code to a running `gato serve` dashboard:
1. Run `gato serve qr` to fetch the active phone-reachable dashboard URL and refresh `serve-qr.png`.
2. Include the returned URL (with its transport label) and print the returned `serve-qr.png` path in backticks on its own bullet line so the user can click it to open a razor-sharp Kitty Graphics QR preview.
3. If no server is running, tell the user to run `gato serve --host 0.0.0.0` (or `gato serve --remote`) or open Remote Access in Gato.

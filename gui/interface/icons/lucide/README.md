# lucide icons (checked in)

Plain svg icon components for the app, one file per glyph, drawn through
`outlineIcon` in `../icon.tsx`. The shapes come from `lucide-static@0.508.0`
and the wanted set is listed in `icons.json`.

To add one: copy the shape elements from `lucide-static`'s
`icons/<name>.svg` into `icons/<Name>.tsx`, following any file here, then add
its export to `index.ts` and its name to `icons.json`. The svg root's stroke
and size attributes belong to `outlineIcon`, so only the shapes carry over.

Four icons use the current lucide name for a glyph the app once imported
under an older one:

- `ArrowUpRightFromSquare` -> `SquareArrowOutUpRight`
- `GitCommit` -> `GitCommitHorizontal`
- `Globe2` -> `Earth`
- `MoreHorizontal` -> `Ellipsis`

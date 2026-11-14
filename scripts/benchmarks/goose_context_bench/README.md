# goose context bench

Throwaway docs task for measuring goose's context behaviour with a local model (ollama).
`sh all.sh` runs five arms (baseline, compaction at 0.3, `--max-turns 6`, lean `--system` rules, lean +
compaction) against the 7-file `corpus/`, one run each, and prints wall time, tool calls, token totals, final
context and how many corpus files `INDEX.md` mentions. Needs goose and ollama with `gemma4-e4b-32k`.
Results and caveats: `docs/archive/GOOSE_GLM_LOCAL_OPTIMIZATIONS.md` § "goose context knobs".

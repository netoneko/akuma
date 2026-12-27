# Brief: theories about what limits LLM decode on a Radeon 840M, and tests that could kill them

**Time box 40 minutes.** Write `REPORT.md` early and keep it current; code in `draft/`. No subagents. The GPU machine is not reachable.
Work only in this directory; `../llama-akuma-hip` may be read, not changed. **Never open GPL/LGPL source.** Mark claims
measured / read / estimate. A theory without a prediction that could turn out false does not count.

## State
LFM3-1.7B Q4_K_M, gfx1153 (4 CUs, 2400 MHz), 120 GB/s peak reads. A token is 333 launches, 12.2 ms, no idle gaps. Server 92 tok/s with guessing.
A pass of 1/2/3/4 tokens costs 12.7 / 14.2 / 17.8 / 21.8 ms in the server. `PREVIOUS-REPORT.md` is your last review. Its Q4-down patch was
measured since: 109.1 -> 107.6 us a launch, whole tokens +0.3 %, noise. So LDS residency is not what holds that kernel at ~80 GB/s.

## Part A: guessing. You can measure this one
`turns.txt` holds 205 recorded turns (task, context, output as token ids; its format is in `draft-sim.cpp`), and `draft-sim.cpp` scores
`src/ngram-adapt.h` on it with every task held out of its own tables: 94.7 tok/s from the conversation only, 101.7 with past turns.
The server measures less (90.3 and 92.0 on 20 requests). Compile: `g++ -O2 -std=c++17 -Isrc -I../llama-akuma-hip/include -I../llama-akuma-hip/ggml/include draft-sim.cpp`
1. What is the ceiling? Give the tok/s of an oracle for these pass costs, and of the best predictor that sees only the context.
2. Which theories about how an agent's text repeats explain the misses? Classify the misses first, then test ideas: copying from a tracked source
   position, skipping over changed tokens, structure of tool calls and paths, blending predictors, odds by depth, two alternatives for one position.
3. Improve the predictor. **Develop on half of the tasks and report the other half once**, both numbers. It must stay below ~50 us a pass.
4. Why does the server gain less than the simulation?

## Part B: hardware. Theory only
5. Why does the Q4 kernel read at ~99 GB/s for gate/up and ~80 for ffn_down and the small products? Give competing explanations, each with the
   one experiment that separates it from the others.
6. Is 12.2 ms near a real bound at this memory speed and clock? Build the bound from its parts and say which part is weakest.
7. The strangest idea you believe has more than a 10 % chance of saving 1 ms a token.

## Deliverable
`REPORT.md`: theories ranked by expected gain times probability, each with its prediction and the killing test; Part A's tables.
`draft/ngram-adapt.h`: the improved predictor as a drop-in replacement with the same interface, if it wins on the held-out half.

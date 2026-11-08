# Deterministic multicore execution

SeX 0.2 uses all logical CPUs by default through one shared Rayon worker pool.
`RAYON_NUM_THREADS=N` can pin a run to an explicit worker count for benchmarks,
resource control, and reproducibility checks.

The parallel work is deliberately limited to independent or exactly reducible
operations:

- arbitrary-Q and Q1.63-input bigint FIR products are split into tap ranges;
  workers return exact GMP integer partial sums, which are added before the one
  permitted output rounding;
- independent audio channels run concurrently in native and bigint resamplers;
- bigint gain/mix work runs across samples or frames, while stateful DC and
  convolution stages run one ordered stream per channel;
- seeded dither/noise shaping preserves sample order within each channel but
  processes channels concurrently;
- exact PCM-error sums, normalization peaks, and normalization scaling use
  integer parallel reductions or ordered indexed collection;
- FIR-bank accumulator admission checks run independently per phase;
- arbitrary-precision Kaiser coefficient phases are designed independently and
  then concatenated in phase order;
- sampled bigint response analysis retains its existing deterministic
  phase-parallel implementation.

BigQ streaming history stores reference-counted immutable samples. Each decoded
sample is copied into GMP storage once; FIR scratch windows clone only cheap
references instead of cloning every arbitrary-width integer for every output
sample.

Integer addition and maximum are exact and associative. Indexed parallel
collections are merged in the original phase/channel/frame order. Stateful
algorithms remain sequential inside each channel. Consequently changing the
worker count changes scheduling and speed, not coefficients, samples, dither
streams, reports, or output bytes.

Small FIRs stay in one Rayon task to avoid fragmenting cheap work. Native FIR
dot products retain their exact SIMD backend; multicore scaling there comes
primarily from independent channels. The largest gain is expected in
`until-40k`, where a single output sample contains tens of thousands of GMP
products.

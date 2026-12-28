#pragma once

#include <hip/hip_runtime.h>
#include "formats.h"

namespace mv {

// F32 input and output. The input and weight bases must be 16-byte aligned.
// All device buffers stay live until the stream has completed.
hipError_t launch_q4(Variant variant, int k, int rows, const uint8_t *weights,
                    const float *x, float *y, hipStream_t stream = nullptr);
hipError_t launch_q6(Variant variant, int k, int rows, const uint8_t *weights,
                    const float *x, float *y, hipStream_t stream = nullptr);
hipError_t launch_q4_gate(Variant variant, int k, int rows, const uint8_t *gate,
                         const uint8_t *up, const float *x, float *y,
                         hipStream_t stream = nullptr);

} // namespace mv

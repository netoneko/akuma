// Prints hipDeviceProp_tR0600 field offsets and HIP enum values from AMD's HIP headers (MIT)
// for src/props.rs. Build with the HIP install's headers on the include path:
//   clang++ -I/opt/hip/include tools/props.cpp -o props && ./props
// Headers used: TheRock 10.2.0 (HIP 7.1), as installed under /opt/hip/include.
#define __HIP_PLATFORM_AMD__ 1
#include <hip/hip_runtime_api.h>
#include <stddef.h>
#include <stdio.h>
#define O(f) printf("pub const %s: usize = %zu;\n", #f, offsetof(hipDeviceProp_tR0600, f));
#define C(n) printf("pub const %s: i64 = %lld;\n", #n, (long long)(n));
int main() {
    printf("pub const SIZE: usize = %zu;\n", sizeof(hipDeviceProp_tR0600));
    O(name) O(totalGlobalMem) O(sharedMemPerBlock) O(regsPerBlock) O(warpSize) O(maxThreadsPerBlock)
    O(maxThreadsDim) O(maxGridSize) O(clockRate) O(totalConstMem) O(major) O(minor) O(multiProcessorCount)
    O(l2CacheSize) O(maxThreadsPerMultiProcessor) O(computeMode) O(integrated) O(canMapHostMemory)
    O(concurrentKernels) O(pciBusID) O(pciDeviceID) O(pciDomainID) O(asyncEngineCount) O(unifiedAddressing)
    O(memoryClockRate) O(memoryBusWidth) O(sharedMemPerMultiprocessor) O(regsPerMultiprocessor)
    O(managedMemory) O(isMultiGpuBoard) O(concurrentManagedAccess) O(pageableMemoryAccess)
    O(sharedMemPerBlockOptin) O(cooperativeLaunch) O(gcnArchName) O(maxSharedMemoryPerMultiProcessor)
    O(clockInstructionRate) O(arch) O(hostNativeAtomicSupported) O(uuid) O(luid)
    C(hipDeviceAttributeCooperativeLaunch) C(hipDeviceAttributeMaxSharedMemoryPerBlock)
    C(hipDeviceAttributeMultiprocessorCount) C(hipDeviceAttributeWarpSize) C(hipDeviceAttributeComputeCapabilityMajor)
    C(hipDeviceAttributeComputeCapabilityMinor) C(hipDeviceAttributeIntegrated) C(hipDeviceAttributeMaxThreadsPerBlock)
    C(hipDeviceAttributeSharedMemPerBlockOptin) C(hipDeviceAttributeL2CacheSize) C(hipDeviceAttributeClockRate)
    C(hipDeviceAttributeMemoryBusWidth) C(hipDeviceAttributeMaxSharedMemoryPerMultiprocessor)
    C(hipDeviceAttributeConcurrentManagedAccess) C(hipDeviceAttributePageableMemoryAccess)
    C(hipDeviceAttributeVirtualMemoryManagementSupported) C(hipDeviceAttributeManagedMemory)
    C(hipHostRegisterDefault) C(hipHostRegisterPortable) C(hipHostRegisterMapped) C(hipHostRegisterReadOnly)
    C(hipHostMallocDefault) C(hipHostMallocPortable) C(hipHostMallocMapped) C(hipHostMallocNonCoherent) C(hipHostMallocCoherent)
    C(hipMemAdviseSetCoarseGrain) C(hipMemAdviseUnsetCoarseGrain) C(hipMemAdviseSetReadMostly)
    C(hipFuncAttributeMaxDynamicSharedMemorySize) C(hipFuncAttributePreferredSharedMemoryCarveout)
    C(hipStreamDefault) C(hipStreamNonBlocking) C(hipEventDefault) C(hipEventDisableTiming) C(hipEventBlockingSync)
    C(hipMemcpyHostToHost) C(hipMemcpyHostToDevice) C(hipMemcpyDeviceToHost) C(hipMemcpyDeviceToDevice) C(hipMemcpyDefault)
    C(hipErrorNotSupported) C(hipErrorInvalidValue) C(hipErrorPeerAccessUnsupported) C(hipErrorHostMemoryAlreadyRegistered)
    C(hipErrorNotReady) C(hipErrorInvalidHandle) C(hipErrorCooperativeLaunchTooLarge) C(hipErrorInvalidDeviceFunction)
    return 0;
}

/*
 * alsa-retry.so: LD_PRELOAD shim for snd_pcm_set_params.
 *
 * Akuma's ALSA default is plug (to 48 kHz) over the OSS plugin on /dev/dsp. For a
 * 44.1 kHz stream one buffer time has no period answer there: a request that lands
 * on 42652 us fails with "Unable to set period time 10663", while every other value
 * tried opens. Chromium requests exactly that for 44.1 kHz media (Bandcamp) and then
 * plays silently. On failure this retries with longer latencies; a call that already
 * succeeds is passed through untouched.
 *
 * Written from the documented public signature of snd_pcm_set_params (ALSA's API
 * reference); no ALSA source was read. Build on the target:
 *   gcc -O2 -shared -fPIC -o /usr/local/lib/alsa-retry.so alsa-retry.c -ldl
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>

typedef struct snd_pcm snd_pcm_t;
typedef int (*set_params_fn)(snd_pcm_t *, int, int, unsigned, unsigned, int, unsigned);

int snd_pcm_set_params(snd_pcm_t *pcm, int format, int access, unsigned channels, unsigned rate,
                       int soft_resample, unsigned latency)
{
    static set_params_fn real;
    if (!real)
        real = (set_params_fn)dlsym(RTLD_NEXT, "snd_pcm_set_params");
    if (!real)
        return -38; /* ENOSYS */
    int err = real(pcm, format, access, channels, rate, soft_resample, latency);
    if (err >= 0)
        return err;
    static const unsigned tries[] = {50000, 60000, 85000, 100000, 150000};
    for (unsigned i = 0; i < sizeof tries / sizeof tries[0]; i++) {
        if (tries[i] <= latency)
            continue;
        int e = real(pcm, format, access, channels, rate, soft_resample, tries[i]);
        if (e >= 0) {
            fprintf(stderr, "alsa-retry: %u Hz latency %u us refused (%d); opened with %u us\n", rate,
                    latency, err, tries[i]);
            return e;
        }
    }
    return err;
}

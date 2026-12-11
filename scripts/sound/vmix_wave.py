#!/usr/bin/env python3
"""Generate vmix rig inputs; measure recorded tone levels, gaps and residuals.

No third-party modules. Each analyze invocation takes one scenario recording (or
--start/--end isolates a scenario in the combined rig out.wav). Levels are peak
S16 units. A 50 ms window contains integer cycles of 440 and 660 Hz. Fit both
quadratures, so arbitrary capture phase does not change measured amplitude.
"""
import argparse
import array
import json
import math
from pathlib import Path
import sys
import wave


def write_wave(path, rate, seconds, frequencies, amplitude=6000):
    data = array.array('h')
    for i in range(round(rate * seconds)):
        value = round(sum(amplitude * math.sin(2 * math.pi * f * i / rate) for f in frequencies))
        data.extend((value, value))
    if sys.byteorder != 'little':
        data.byteswap()
    with wave.open(str(path), 'wb') as out:
        out.setparams((2, 2, rate, 0, 'NONE', 'not compressed'))
        out.writeframes(data.tobytes())


def generate(directory):
    directory.mkdir(parents=True, exist_ok=True)
    for name, rate, duration, frequencies in [
        ('tone440-48.wav', 48000, 3, [440]),
        ('tone660-44.wav', 44100, 3, [660]),
        ('long440.wav', 48000, 8, [440]),
        ('short660.wav', 44100, 0.5, [660]),
    ]:
        write_wave(directory / name, rate, duration, frequencies)


def analyze(path, start, end, frequencies):
    with wave.open(str(path), 'rb') as source:
        if source.getparams()[:3] != (2, 2, 48000):
            raise ValueError('expected 48 kHz S16_LE stereo')
        rate = source.getframerate()
        raw = array.array('h', source.readframes(source.getnframes()))
    if sys.byteorder != 'little':
        raw.byteswap()
    data = raw[::2]
    data = data[round(start * rate):round(end * rate) if end is not None else None]
    window = 2400
    bases = [(f, [math.sin(2 * math.pi * f * i / rate) for i in range(window)],
              [math.cos(2 * math.pi * f * i / rate) for i in range(window)]) for f in frequencies]
    rows = []
    for offset in range(0, len(data) - window + 1, window):
        block = data[offset:offset + window]
        fitted = [0.0] * window
        levels = {}
        phases = {}
        for frequency, sine, cosine in bases:
            a = 2 * sum(x * y for x, y in zip(block, sine)) / window
            b = 2 * sum(x * y for x, y in zip(block, cosine)) / window
            levels[str(frequency)] = math.hypot(a, b)
            phases[str(frequency)] = math.atan2(b, a)
            for i in range(window):
                fitted[i] += a * sine[i] + b * cosine[i]
        residual = math.sqrt(sum((x - y)**2 for x, y in zip(block, fitted)) / window)
        rows.append({'seconds': start + offset / rate, 'levels': levels, 'phases_radians': phases, 'residual_rms': residual})
    summary = {'file': str(path), 'seconds': len(data) / rate, 'window_seconds': 0.05,
               'peak': max(map(abs, data), default=0), 'windows': len(rows), 'tones': {}}
    for frequency in frequencies:
        key = str(frequency)
        levels = [r['levels'][key] for r in rows]
        peak = max(levels, default=0)
        active = [i for i, level in enumerate(levels) if level > max(10, peak * 0.1)]
        if active:
            interior = levels[active[0] + 1:active[-1]]
            median = sorted(interior)[len(interior) // 2] if interior else peak
            gaps = sum(level < median * 0.9 for level in interior)
            steps = []
            for i in range(active[0] + 1, active[-1] + 1):
                if min(levels[i - 1], levels[i]) > median * 0.9:
                    expected = 2 * math.pi * frequency * window / rate
                    difference = rows[i]['phases_radians'][key] - rows[i - 1]['phases_radians'][key] - expected
                    steps.append(abs(math.remainder(difference, 2 * math.pi)) * 180 / math.pi)
            summary['tones'][key] = {
                'span_seconds': (active[-1] - active[0] + 1) * 0.05,
                'median_peak_level': median, 'min_interior_peak_level': min(interior, default=peak),
                'low_windows_below_90_percent': gaps,
                'max_adjacent_phase_step_degrees': max(steps, default=0),
            }
        else:
            summary['tones'][key] = None
    summary['max_window_residual_rms'] = max((r['residual_rms'] for r in rows), default=0)
    return summary, rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--generate', type=Path)
    parser.add_argument('recording', nargs='?', type=Path)
    parser.add_argument('--start', type=float, default=0)
    parser.add_argument('--end', type=float)
    parser.add_argument('--frequencies', nargs='+', type=int, default=[440, 660])
    parser.add_argument('--windows-json', type=Path)
    args = parser.parse_args()
    if args.generate:
        generate(args.generate)
    if args.recording:
        summary, rows = analyze(args.recording, args.start, args.end, args.frequencies)
        print(json.dumps(summary, indent=2))
        if args.windows_json:
            args.windows_json.write_text(json.dumps(rows, indent=2) + '\n')
    if not args.generate and not args.recording:
        parser.error('supply --generate DIRECTORY or RECORDING.wav')


if __name__ == '__main__':
    main()

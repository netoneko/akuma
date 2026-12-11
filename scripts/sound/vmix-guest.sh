#!/bin/sh
# Copy as /root/snd/snd-test.sh. Inputs: vmix_wave.py --generate DIRECTORY.
# Keep the serial statuses and time boundaries alongside QEMU's out.wav.
cd /root/snd || exit 1
play() { aplay -D oss "$1"; }
mark() { echo "VMIX $* uptime=$(cut -d' ' -f1 /proc/uptime)"; }
mark single-start
play tone440-48.wav; mark "single-rc=$?"
sleep 1
mark pair-start
play tone440-48.wav & a=$!
play tone660-44.wav & b=$!
wait "$a"; mark "pair440-rc=$?"
wait "$b"; mark "pair660-rc=$?"
sleep 1
mark joins-start
play long440.wav & a=$!
sleep 1
for i in 1 2 3; do
    play short660.wav; mark "short$i-rc=$?"
    sleep 1
done
wait "$a"; mark "long-rc=$?"
sleep 1
mark zero-start
# 768000 bytes at default 48k/S16/stereo is four seconds, finitely bounded.
dd if=/dev/zero of=/dev/dsp bs=4096 count=188 & b=$!
play tone440-48.wav; mark "zero-tone-rc=$?"
wait "$b"; mark "dd-rc=$?"
mark done
poweroff -f

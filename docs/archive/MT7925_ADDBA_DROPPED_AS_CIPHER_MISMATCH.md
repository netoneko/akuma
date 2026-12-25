# MT7925: Block Ack never started, because the AP's action frames were dropped as cipher mismatches (2026-12-25)

## Symptom

On the Yoga7 (MT7925, `wifi-ht` merged in `096c2544`), the station associated `HT20 nss=2` and sent ADDBA
requests on TID 0, 49 of them in one download, but no `BA TX … start ok` ever appeared, the AP never offered an
RX agreement (`rx_ampdu_mpdu=0`), and throughput stayed where legacy had it: HTTP download 0.71-0.75 MB/s, `nc`
upload 1.20 MB/s for a 64 MiB file.

## Diagnosis

A diagnostic build logged every action frame from the AP before parsing (`ba-diag action`), every request sent
with its bytes (`ba-diag tx-frame`), and every Block Ack event handled. Over a 64 MiB download: 20 requests, each
a correct ADDBA Request (category 3, action 0, immediate, TID 0, window 64, a fresh token and SSN), and **zero**
action frames from the AP — the driver never saw a response or a request, so the loss was below the frame loop.

The RX filter (`MT_WF_RFCR`) drops only control, FCS-failed and other-BSS frames, and the RXD packet-type
classifier matched mt76's (`mt7925_queue_rx_skb`). The difference was in `akuma_mt7925::scan::frame`, which
returned `None` for any frame with a security mode and `CM` (cipher mismatch), `CLM` or `ICV_ERR` in RXD DW1.
`mt7925_mac_fill_rx` (FreeBSD's mt76, BSD-3-Clause-Clear) drops only a header-translated frame with `CM`, and
otherwise just withholds `RX_FLAG_DECRYPTED`. Once the pairwise key is installed, the MAC tags frames from the AP
with the link's cipher, so an unprotected management frame — every ADDBA request, response and DELBA — comes
with `CM` set and was discarded.

The same read found the FCS check reading RXD DW1 bit 27, which is the low bit of the band index
(`MT_RXD1_NORMAL_BAND_IDX`, bits 27-28); the FCS error is DW3 bit 24. Harmless on the Yoga's single band 0.

## Fix

`scan::frame` drops on `ICV_ERR`, a DW3 FCS error and header translation; a `CM`/`CLM` frame is passed up with
`decrypted: None`. That cannot admit forged data: the station's receive path refuses an unprotected data frame
on a keyed link (`rx_clear`, unless EAPOL) and a protected one without a decryption result (`rx_undecrypted`),
and `ba::Action::parse` refuses a protected action frame. Host test
`a_cipher_mismatch_is_cleartext_and_an_icv_error_is_dropped`. The `ba-diag` lines stay, capped at 40 per boot.

## Verification (Yoga7, entry 0)

Right after association: the AP's ADDBA request arrives and `BA RX tid=0 ssn=1 win=64 start ok`; its response
to our request (status 0) gives `BA TX tid=0 ssn=401 win=64 start ok`. Over the transfers `rx_ampdu_mpdu` reached
103 893, with `rx_replayed`, `rx_clear`, `rx_undecrypted`, `tx_failed`, queue drops and `rx_stalls` all 0.

| 64 MiB, md5-checked | before | after |
|---|---|---|
| HTTP download to the Yoga | 0.71, 0.75 MB/s | 1.64, 0.88 MB/s |
| `nc` upload from the Yoga | 1.20 MB/s | 1.50 MB/s |

## Still open

- Throughput is still far below the link: aggregation removes one limit, not the main one
  (`WIFI_THROUGHPUT_THEORIES.md`: the TCP send window, the polled radio). The second download's fall back to
  0.88 MB/s is unexplained.
- The ssh session that ran each download ended with "closed by remote host" after printing its result, before
  and after this fix.
- `wifi_ht=0` (legacy fallback) was not re-tested on this build.

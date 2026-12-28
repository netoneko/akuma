# A quiet command over Akuma's ssh ran up to ten times

2026-12-28. A model download was started on one Akuma machine from another with `ssh host 'nohup sh get.sh & curl ...'`.
A minute later at least seven copies of the download were running there, all writing one file.

## Cause

Two faults, each harmless without the other:

1. **sshd did not answer the client's keepalive while a command ran.** `SSH_MSG_GLOBAL_REQUEST` was answered in
   `handle_message` only. The loop that bridges a running command reads the socket itself, in two places (before and after the
   client's end of input), and dropped the request in both.
2. **The client ran the command again.** With no answer for 15 s it took the connection for dead, and `run` reconnected and
   repeated the whole session, by design up to ten times. For a shell that is a new prompt. For a command it is a second run:
   the first one may have finished or still be running.

So any command that printed nothing for 15 s was repeated: `ssh host 'sleep 25; echo done'` never returned.
OpenSSH clients were not affected unless `ServerAliveInterval` was set; then they gave up instead.

## Fix

- `answer_global_request` in `userspace/sshd/src/protocol.rs`, called by all three places that read a client's messages.
- In the client a connection lost after the `exec` request was sent is `ClientError::Fatal`: exit 255 and "it was not sent again".
  Failures before that still reconnect, and so does a shell.

## Verification

- `scripts/ssh_client_suite.py`, new case `command-lost`: the server accepts the command and hangs up. The old client connects
  again, the new one does not. New client 19 of 19 (18 existing cases, then the new one).
- Between two Akuma machines, new client and new sshd: `echo run >> /tmp/runs; sleep 25; echo done` returned after 25.5 s with one
  line in the file; an exit code of 7 arrived as 7.
- `sshd` host tests: 79 passed.

A new client with an old sshd reports an error after 15 s of silence instead of repeating the command; `SSH_ALIVE_INTERVAL=0` avoids it.

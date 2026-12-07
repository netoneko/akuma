#!/bin/sh
# Offline hard link creation for image builders. Unlike link(2), debugfs ln
# adds only a directory entry: the caller must update i_links_count itself.
# Usage: sh scripts/debugfs-link.sh DEBUGFS IMAGE SOURCE DESTINATION
# Paths are debugfs command arguments (the image builders use no whitespace).
set -eu
LC_ALL=C
export LC_ALL
debugfs=$1
image=$2
source_path=$3
destination=$4

source_stat=$("$debugfs" -R "stat $source_path" "$image" 2>/dev/null)
inode=$(printf '%s\n' "$source_stat" | awk '/^Inode:/ {print $2}')
links=$(printf '%s\n' "$source_stat" | awk '/^Links:/ {print $2}')
case "$inode:$links" in
    *[!0-9:]* | :* | *:) echo "debugfs-link: cannot stat $source_path" >&2; exit 1 ;;
esac
if [ "$links" -ge 65535 ]; then
    echo "debugfs-link: too many links to $source_path" >&2
    exit 1
fi
# debugfs often exits successfully even when a command fails. Check its
# results, and reject an existing destination rather than overcounting it.
if "$debugfs" -R "stat $destination" "$image" 2>/dev/null | grep -q '^Inode:'; then
    echo "debugfs-link: destination exists: $destination" >&2
    exit 1
fi
"$debugfs" -w -R "ln $source_path $destination" "$image" >/dev/null 2>&1
destination_inode=$("$debugfs" -R "stat $destination" "$image" 2>/dev/null | awk '/^Inode:/ {print $2}')
if [ "$destination_inode" != "$inode" ]; then
    echo "debugfs-link: failed to link $destination" >&2
    exit 1
fi
links=$((links + 1))
"$debugfs" -w -R "set_inode_field $source_path links_count $links" "$image" >/dev/null 2>&1
actual_links=$("$debugfs" -R "stat $source_path" "$image" 2>/dev/null | awk '/^Links:/ {print $2}')
if [ "$actual_links" != "$links" ]; then
    echo "debugfs-link: failed to update link count for $source_path" >&2
    exit 1
fi

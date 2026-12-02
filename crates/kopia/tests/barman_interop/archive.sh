#!/usr/bin/env bash
# The archive_command of the clusters run.sh starts, called as
# `archive.sh %p %f`: archives the file to every interop server with
# barman-cloud, then keeps a local copy for the test to compare against.
# Any failure fails the command, so postgres retries the whole file.
set -euo pipefail

path=$1
name=$2

IFS=, read -ra servers <<<"$BARMAN_INTEROP_SERVERS"
for entry in "${servers[@]}"; do
	server=${entry%%:*}
	compression=${entry#*:}
	flags=()
	if [[ $compression != none ]]; then
		flags+=("--$compression")
	fi
	barman-cloud-wal-archive \
		--cloud-provider aws-s3 \
		--endpoint-url "$BARMAN_INTEROP_ENDPOINT" \
		"${flags[@]}" \
		"$BARMAN_INTEROP_DEST_URL" "$server" "$path"
done

copy=$BARMAN_INTEROP_COPY_DIR/$name
if [[ -e $copy ]]; then
	cmp -s "$path" "$copy"
else
	cp "$path" "$copy.tmp"
	mv "$copy.tmp" "$copy"
fi

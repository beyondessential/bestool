#!/usr/bin/env bash
# Archives a throwaway cluster's WAL with barman-cloud, across a timeline
# switch, under each compression the library reads, then runs the
# barman_interop test over those archives.
#
# Needs an S3-compatible store, python3 with venv, the postgres server
# binaries (found on PATH, in PG_BINDIR, or under /usr/lib/postgresql), and
# what psycopg2 builds against (pg_config and the python headers).
#
# Env: BARMAN_INTEROP_ENDPOINT (e.g. http://127.0.0.1:9000),
# BARMAN_INTEROP_BUCKET (created if missing), BARMAN_INTEROP_ACCESS_KEY,
# BARMAN_INTEROP_SECRET_KEY, and optionally BARMAN_INTEROP_REGION (default
# us-east-1). Each run writes under a fresh key prefix.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

: "${BARMAN_INTEROP_ENDPOINT:?}" "${BARMAN_INTEROP_BUCKET:?}"
: "${BARMAN_INTEROP_ACCESS_KEY:?}" "${BARMAN_INTEROP_SECRET_KEY:?}"
export BARMAN_INTEROP_REGION=${BARMAN_INTEROP_REGION:-us-east-1}
BARMAN_INTEROP_PREFIX=barman-interop/$(date -u +%Y%m%dT%H%M%SZ)-$RANDOM
export BARMAN_INTEROP_PREFIX
export BARMAN_INTEROP_DEST_URL=s3://$BARMAN_INTEROP_BUCKET/$BARMAN_INTEROP_PREFIX
export BARMAN_INTEROP_SERVERS=interop-zstd:zstd,interop-gzip:gzip,interop-none:none
export AWS_ACCESS_KEY_ID=$BARMAN_INTEROP_ACCESS_KEY
export AWS_SECRET_ACCESS_KEY=$BARMAN_INTEROP_SECRET_KEY
export AWS_DEFAULT_REGION=$BARMAN_INTEROP_REGION

if [[ -z ${PG_BINDIR:-} ]]; then
	if command -v initdb >/dev/null; then
		PG_BINDIR=$(dirname "$(command -v initdb)")
	else
		PG_BINDIR=$(printf '%s\n' /usr/lib/postgresql/*/bin | sort -V | tail -n1)
	fi
fi

work=$(mktemp -d)
primary=$work/primary
standby=$work/standby
primary_port=5432
standby_port=5433
export BARMAN_INTEROP_COPY_DIR=$work/copies
mkdir "$BARMAN_INTEROP_COPY_DIR"

cleanup() {
	local status=$?
	for dir in "$primary" "$standby"; do
		if [[ -f $dir/postmaster.pid ]]; then
			"$PG_BINDIR/pg_ctl" -D "$dir" -m immediate stop >/dev/null || true
		fi
	done
	if ((status != 0)); then
		for log in "$work"/*.log; do
			[[ -f $log ]] || continue
			echo "--- $log"
			tail -n 50 "$log"
		done
	fi
	rm -rf "$work"
}
trap cleanup EXIT

echo "installing barman-cloud"
python3 -m venv "$work/venv"
"$work/venv/bin/pip" install --quiet --disable-pip-version-check \
	'barman[cloud,zstandard]==3.21.0' \
	'boto3==1.44.15' \
	'psycopg2==2.9.13' \
	'zstandard==0.25.0'
export PATH=$work/venv/bin:$PG_BINDIR:$PATH

python3 - <<'PY'
import os

import boto3
import botocore.exceptions

s3 = boto3.client(
    "s3",
    endpoint_url=os.environ["BARMAN_INTEROP_ENDPOINT"],
    region_name=os.environ["BARMAN_INTEROP_REGION"],
)
bucket = os.environ["BARMAN_INTEROP_BUCKET"]
try:
    s3.head_bucket(Bucket=bucket)
except botocore.exceptions.ClientError:
    s3.create_bucket(Bucket=bucket)
PY

sql() {
	local port=$1
	shift
	psql -X -q -At -v ON_ERROR_STOP=1 -h "$work" -p "$port" -U interop -d postgres -c "$@"
}

# Fills a little over a segment with WAL, then closes the segment so it is
# archived.
churn() {
	sql "$1" "insert into filler select g, repeat(md5(g::text), 8) from generate_series(1, 60000) g"
	sql "$1" "select pg_switch_wal()" >/dev/null
}

wait_for() {
	local what=$1
	shift
	for _ in $(seq 1 120); do
		if "$@"; then
			return 0
		fi
		sleep 1
	done
	echo "timed out waiting for $what" >&2
	return 1
}

archived() {
	! compgen -G "$1/pg_wal/archive_status/*.ready" >/dev/null
}

replayed() {
	[[ $(sql "$standby_port" "select pg_last_wal_replay_lsn() >= '$1'") == t ]]
}

echo "starting the primary"
initdb -D "$primary" -U interop --auth=trust --no-sync >"$work/initdb.log"
cat >>"$primary/postgresql.conf" <<EOF
listen_addresses = ''
unix_socket_directories = '$work'
port = $primary_port
wal_level = replica
archive_mode = on
archive_command = '"$here/archive.sh" "%p" "%f"'
max_wal_senders = 4
EOF
pg_ctl -D "$primary" -l "$work/primary.log" -w start >/dev/null
sql "$primary_port" "create table filler (id bigint, pad text)"
churn "$primary_port"
churn "$primary_port"

echo "starting a standby"
pg_basebackup -h "$work" -p "$primary_port" -U interop -D "$standby" -R -X stream -c fast
echo "port = $standby_port" >>"$standby/postgresql.auto.conf"
pg_ctl -D "$standby" -l "$work/standby.log" -w start >/dev/null
churn "$primary_port"
churn "$primary_port"
sql "$primary_port" "insert into filler select g, md5(g::text) from generate_series(1, 1000) g"

lsn=$(sql "$primary_port" "select pg_current_wal_lsn()")
wait_for "the standby to replay to $lsn" replayed "$lsn"
wait_for "the primary to archive" archived "$primary"

echo "promoting the standby to timeline 2"
# Stop without a shutdown checkpoint. A fast stop switches WAL when archiving is
# on, which completes and archives the segment the standby is part-way through:
# the standby then promotes either on the segment boundary, archiving no partial
# segment at all, or inside a segment the archive also holds complete, depending
# on how much of the shutdown it streamed before the connection went. Stopping
# immediately leaves the primary's last segment unfinished and unarchived, so
# the standby always promotes inside it and archives it as the partial one.
pg_ctl -D "$primary" -m immediate -w stop >/dev/null
archived "$primary" || { echo "the primary stopped with WAL unarchived" >&2; exit 1; }
pg_ctl -D "$standby" -w promote >/dev/null
churn "$standby_port"
churn "$standby_port"
wait_for "the standby to archive" archived "$standby"
pg_ctl -D "$standby" -m fast -w stop >/dev/null
archived "$standby" || { echo "the standby stopped with WAL unarchived" >&2; exit 1; }
compgen -G "$BARMAN_INTEROP_COPY_DIR/*.partial" >/dev/null ||
	{ echo "no partial segment archived: the standby promoted on a segment boundary" >&2; exit 1; }

BARMAN_INTEROP_SEGMENT_SIZE=$(
	pg_controldata "$standby" | awk -F: '/^Bytes per WAL segment/ { gsub(/ /, "", $2); print $2 }'
)
export BARMAN_INTEROP_SEGMENT_SIZE

(cd "$BARMAN_INTEROP_COPY_DIR" && echo "archived:" *)
cargo test --manifest-path "$here/../../Cargo.toml" --features barman --test barman_interop \
	-- --ignored --nocapture

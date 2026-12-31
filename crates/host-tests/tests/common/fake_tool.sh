#!/bin/sh
# Stands in for systemctl, systemd-run, and docker inside a test namespace, which has no
# systemd and must not reach the real Docker. It records each call, keeps the state of units
# as files, and runs the commands of our own units, so the real rules are loaded.
state=/run/fake
tool=${0##*/}
echo "$tool $*" >> $state/log

start() {
	unit=$1
	needs=/etc/systemd/system/$unit.d/neoraptor.conf
	if [ -e "$needs" ] && grep -q '^Requires=neoraptor-fence.service$' "$needs"; then
		[ -e $state/active/neoraptor-fence.service ] || exit 1
	fi
	if [ -e "/etc/systemd/system/$unit" ]; then
		sed -n "s/^$2=//p" "/etc/systemd/system/$unit" > $state/commands
		while read -r line; do $line > /dev/null || exit 1; done < $state/commands
	fi
	# As Docker does with a container that has the restart policy `always`.
	if [ "$unit" = docker.service ] && [ -e $state/always ] && [ -e $state/network ]; then
		touch $state/attached
	fi
	touch "$state/active/$unit"
}

stop() {
	rm -f "$state/active/$1"
	# As systemd does for a unit that requires the stopped one.
	if [ "$1" = neoraptor-fence.service ] && [ -e /etc/systemd/system/docker.service.d/neoraptor.conf ]; then
		rm -f $state/active/docker.service
	fi
}

case "$tool $1" in
"docker ps") cat $state/containers ;;
"docker network")
	case $2 in
	inspect) [ -e $state/network ] ;;
	create) touch $state/network ;;
	rm) [ ! -e $state/attached ] && rm $state/network ;;
	esac
	;;
"systemd-run "*)
	nft list table inet neoraptor_host > /dev/null 2>&1 && echo "timer started too late" >> $state/log
	while [ "${1#-}" != "$1" ]; do shift; done
	echo "$*" > $state/timer
	touch $state/active/neoraptor-input-rollback.timer
	;;
"systemctl "*)
	verb=$1
	shift
	now=
	[ "$verb" != daemon-reload ] || [ ! -e $state/broken ] || exit 1
	for unit; do
		case $unit in
		--now) now=yes; continue ;;
		-*) continue ;;
		esac
		case $verb in
		is-active) [ -e "$state/active/$unit" ] || exit 3 ;;
		is-enabled) [ -e "$state/enabled/$unit" ] || exit 1 ;;
		enable) touch "$state/enabled/$unit"; [ -z "$now" ] || start "$unit" ExecStart ;;
		disable) rm -f "$state/enabled/$unit"; [ -z "$now" ] || stop "$unit" ;;
		start | restart) start "$unit" ExecStart ;;
		reload-or-restart) start "$unit" ExecReload ;;
		stop) stop "$unit" ;;
		*) echo "fake systemctl: unknown $verb" >&2; exit 1 ;;
		esac
	done
	;;
*) echo "fake $tool: unknown $*" >&2; exit 1 ;;
esac

#!/bin/sh

/package/admin/s6/command/s6-svstat /run/s6-rc/servicedirs/hbbr || exit 1
/package/admin/s6/command/s6-svstat /run/s6-rc/servicedirs/hbbs || exit 1

# Both servers answer a health route on loopback, so the container check sees
# the application and not only the process. A disabled health port is no
# failure, so the probe is skipped then.
hbbr_health_port="${HEALTH_PORT:-21122}"
hbbs_health_port="${HBBS_HEALTH_PORT:-21123}"
if [ "$hbbr_health_port" != "0" ]; then
  wget -q -O /dev/null "http://127.0.0.1:$hbbr_health_port/healthz" || exit 1
fi
if [ "$hbbs_health_port" != "0" ]; then
  wget -q -O /dev/null "http://127.0.0.1:$hbbs_health_port/healthz" || exit 1
fi

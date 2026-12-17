FROM docker.io/library/python:3.13.16-slim-bookworm@sha256:5024f48ba9441d4b13a95d3945abc6365538e3a31109833367a1923523c6efed

# The pinned base predates Bookworm's CVE-2026-103111 (libpcre2),
# CVE-2026-13221 et al. (perl-base), CVE-2026-84782 (libssl3),
# CVE-2026-109518 (apt), CVE-2025-6020 (pam, DLA-4941-1),
# CVE-2026-124851 (libzstd, DLA-4946-1), CVE-2026-85091 (zlib,
# DLA-4951-1), CVE-2026-136270 (glibc, DLA-4975-1), CVE-2026-53613
# (util-linux, DLA-4976-1) and CVE-2026-150246 (shadow, DLA-4990-1)
# fixes. Keep the digest stable while requiring the fixed packages from
# bookworm-security. The base's vulnerable apt runs this install, so disable
# the download retries CVE-2026-109518 depends on.
RUN apt-get update \
    && apt-get install -y -o Acquire::Retries=0 --no-install-recommends --only-upgrade \
        libpcre2-8-0=10.42-1+deb12u2 \
        perl-base=5.36.0-7+deb12u4 \
        libssl3=3.0.22-1~deb12u2 \
        apt=2.6.2 \
        libapt-pkg6.0=2.6.2 \
        libpam0g=1.5.2-6+deb12u3 \
        libpam-modules=1.5.2-6+deb12u3 \
        libpam-modules-bin=1.5.2-6+deb12u3 \
        libpam-runtime=1.5.2-6+deb12u3 \
        libzstd1=1.5.4+dfsg2-5+deb12u1 \
        zlib1g=1:1.2.13.dfsg-1+deb12u1 \
        libc6=2.36-9+deb12u15 \
        libc-bin=2.36-9+deb12u15 \
        util-linux=2.38.1-5+deb12u4 \
        util-linux-extra=2.38.1-5+deb12u4 \
        mount=2.38.1-5+deb12u4 \
        bsdutils=1:2.38.1-5+deb12u4 \
        libblkid1=2.38.1-5+deb12u4 \
        libmount1=2.38.1-5+deb12u4 \
        libsmartcols1=2.38.1-5+deb12u4 \
        libuuid1=2.38.1-5+deb12u4 \
        login=1:4.13.1+dfsg1-0+deb12u1 \
        passwd=1:4.13.1+dfsg1-0+deb12u1 \
    && test "$(dpkg-query -W -f='${Version}' libpcre2-8-0)" = '10.42-1+deb12u2' \
    && test "$(dpkg-query -W -f='${Version}' perl-base)" = '5.36.0-7+deb12u4' \
    && test "$(dpkg-query -W -f='${Version}' libssl3)" = '3.0.22-1~deb12u2' \
    && test "$(dpkg-query -W -f='${Version}' apt)" = '2.6.2' \
    && test "$(dpkg-query -W -f='${Version}' libapt-pkg6.0)" = '2.6.2' \
    && test "$(dpkg-query -W -f='${Version}' libpam0g)" = '1.5.2-6+deb12u3' \
    && test "$(dpkg-query -W -f='${Version}' libpam-modules)" = '1.5.2-6+deb12u3' \
    && test "$(dpkg-query -W -f='${Version}' libpam-modules-bin)" = '1.5.2-6+deb12u3' \
    && test "$(dpkg-query -W -f='${Version}' libpam-runtime)" = '1.5.2-6+deb12u3' \
    && test "$(dpkg-query -W -f='${Version}' libzstd1)" = '1.5.4+dfsg2-5+deb12u1' \
    && test "$(dpkg-query -W -f='${Version}' zlib1g)" = '1:1.2.13.dfsg-1+deb12u1' \
    && test "$(dpkg-query -W -f='${Version}' libc6)" = '2.36-9+deb12u15' \
    && test "$(dpkg-query -W -f='${Version}' libc-bin)" = '2.36-9+deb12u15' \
    && test "$(dpkg-query -W -f='${Version}' util-linux)" = '2.38.1-5+deb12u4' \
    && test "$(dpkg-query -W -f='${Version}' util-linux-extra)" = '2.38.1-5+deb12u4' \
    && test "$(dpkg-query -W -f='${Version}' mount)" = '2.38.1-5+deb12u4' \
    && test "$(dpkg-query -W -f='${Version}' bsdutils)" = '1:2.38.1-5+deb12u4' \
    && test "$(dpkg-query -W -f='${Version}' libblkid1)" = '2.38.1-5+deb12u4' \
    && test "$(dpkg-query -W -f='${Version}' libmount1)" = '2.38.1-5+deb12u4' \
    && test "$(dpkg-query -W -f='${Version}' libsmartcols1)" = '2.38.1-5+deb12u4' \
    && test "$(dpkg-query -W -f='${Version}' libuuid1)" = '2.38.1-5+deb12u4' \
    && test "$(dpkg-query -W -f='${Version}' login)" = '1:4.13.1+dfsg1-0+deb12u1' \
    && test "$(dpkg-query -W -f='${Version}' passwd)" = '1:4.13.1+dfsg1-0+deb12u1' \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY requirements.txt .
RUN python -m pip install --no-cache-dir --only-binary=:all: --require-hashes -r requirements.txt \
    && python -m pip check \
    && python -m pip uninstall -y pip \
    && rm -r /usr/local/lib/python3.13/ensurepip

COPY cloudwatch_logger.py .

ENV VSOCK_PORT 8011
ENV LOG_GROUP /aws/nitro-enclaves/my-enclave
ENV LOG_STREAM enclave-logs
ENV AWS_REGION us-east-2

# Run Python in unbuffered mode
CMD ["python", "-u", "cloudwatch_logger.py"]

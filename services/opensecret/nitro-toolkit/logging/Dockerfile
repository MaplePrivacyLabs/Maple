FROM docker.io/library/python:3.13.18-slim-bookworm@sha256:e7eb637a371cde6969075753238611dfda78dc9eeea4b5790708ebf4f1addee7

# Verify that this pinned 3.13.18 base (rebuilt 2026-12-19) includes
# Bookworm's CVE-2026-103111 (libpcre2), CVE-2026-13221 et al. (perl-base),
# CVE-2026-84782 (libssl3/openssl), CVE-2026-109518 (apt), eMudhra CA removal
# (ca-certificates), CVE-2025-6020 (pam, DLA-4941-1), CVE-2026-124851 (libzstd,
# DLA-4946-1), CVE-2026-85091 (zlib, DLA-4951-1), CVE-2026-136270 (glibc,
# DLA-4975-1), CVE-2026-53613 (util-linux, DLA-4976-1), and CVE-2026-150246
# (shadow, DLA-4990-1) fixes without requiring a build-time apt upgrade.
RUN test "$(dpkg-query -W -f='${Version}' libpcre2-8-0)" = '10.42-1+deb12u2' \
    && test "$(dpkg-query -W -f='${Version}' perl-base)" = '5.36.0-7+deb12u4' \
    && test "$(dpkg-query -W -f='${Version}' libssl3)" = '3.0.22-1~deb12u2' \
    && test "$(dpkg-query -W -f='${Version}' openssl)" = '3.0.22-1~deb12u2' \
    && test "$(dpkg-query -W -f='${Version}' apt)" = '2.6.2' \
    && test "$(dpkg-query -W -f='${Version}' libapt-pkg6.0)" = '2.6.2' \
    && test "$(dpkg-query -W -f='${Version}' ca-certificates)" = '20250419~deb12u2' \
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
    && test "$(dpkg-query -W -f='${Version}' passwd)" = '1:4.13.1+dfsg1-0+deb12u1'

WORKDIR /app

COPY requirements.txt .
RUN python -I -c 'import hashlib, pathlib, pip, pip._vendor.certifi as vc, sys; assert sys.version_info[:2] == (3, 13) and sys.version_info[:3] >= (3, 13, 18), sys.version; assert tuple(int(p) for p in pip.__version__.split(".")[:3]) >= (26, 2, 2), pip.__version__; assert vc.__version__ == "2026.10.19", vc.__version__; assert hashlib.sha256(pathlib.Path(vc.where()).read_bytes()).hexdigest() == "50f79f98dac192b20dbf73f35c56f0b0c557ab267ff5199d1117cc1180b70785"' \
    && python -I -m pip --isolated --disable-pip-version-check install --no-cache-dir --only-binary=:all: --require-hashes -r requirements.txt \
    && python -I -m pip --isolated check \
    && python -I -m pip --isolated uninstall -y pip \
    && rm -r /usr/local/lib/python3.13/ensurepip

COPY cloudwatch_logger.py .

ENV VSOCK_PORT 8011
ENV LOG_GROUP /aws/nitro-enclaves/my-enclave
ENV LOG_STREAM enclave-logs
ENV AWS_REGION us-east-2

# Run Python in unbuffered mode
CMD ["python", "-u", "cloudwatch_logger.py"]

FROM docker.io/library/python:3.13.18-slim-bookworm@sha256:f0fa218d5b06f9b9235024fa061cde2cb141f726de52134471053d2d9b5324a3

# This 3.13.18 base already includes Bookworm's CVE-2026-103111 (libpcre2),
# CVE-2026-13221 et al. (perl-base), CVE-2026-84782 (libssl3/openssl),
# CVE-2026-109518 (apt), and eMudhra CA removal (ca-certificates) updates,
# which are verified before apt runs. It predates CVE-2025-6020 (pam,
# DLA-4941-1), CVE-2026-124851 (libzstd, DLA-4946-1), and CVE-2026-85091
# (zlib, DLA-4951-1), so require those fixed packages from bookworm-security.
RUN test "$(dpkg-query -W -f='${Version}' libpcre2-8-0)" = '10.42-1+deb12u2' \
    && test "$(dpkg-query -W -f='${Version}' perl-base)" = '5.36.0-7+deb12u4' \
    && test "$(dpkg-query -W -f='${Version}' libssl3)" = '3.0.22-1~deb12u2' \
    && test "$(dpkg-query -W -f='${Version}' openssl)" = '3.0.22-1~deb12u2' \
    && test "$(dpkg-query -W -f='${Version}' apt)" = '2.6.2' \
    && test "$(dpkg-query -W -f='${Version}' libapt-pkg6.0)" = '2.6.2' \
    && test "$(dpkg-query -W -f='${Version}' ca-certificates)" = '20250419~deb12u2' \
    && apt-get update \
    && apt-get install -y -o Acquire::Retries=0 --no-install-recommends --only-upgrade \
        libpam0g=1.5.2-6+deb12u3 \
        libpam-modules=1.5.2-6+deb12u3 \
        libpam-modules-bin=1.5.2-6+deb12u3 \
        libpam-runtime=1.5.2-6+deb12u3 \
        libzstd1=1.5.4+dfsg2-5+deb12u1 \
        zlib1g=1:1.2.13.dfsg-1+deb12u1 \
    && test "$(dpkg-query -W -f='${Version}' libpam0g)" = '1.5.2-6+deb12u3' \
    && test "$(dpkg-query -W -f='${Version}' libpam-modules)" = '1.5.2-6+deb12u3' \
    && test "$(dpkg-query -W -f='${Version}' libpam-modules-bin)" = '1.5.2-6+deb12u3' \
    && test "$(dpkg-query -W -f='${Version}' libpam-runtime)" = '1.5.2-6+deb12u3' \
    && test "$(dpkg-query -W -f='${Version}' libzstd1)" = '1.5.4+dfsg2-5+deb12u1' \
    && test "$(dpkg-query -W -f='${Version}' zlib1g)" = '1:1.2.13.dfsg-1+deb12u1' \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY requirements.txt .
RUN python -I -c 'import hashlib, pathlib, pip, pip._vendor.certifi as vc, sys; from pip._vendor.packaging.version import Version; assert sys.version_info[:3] >= (3, 13, 18), sys.version; assert Version(pip.__version__) >= Version("26.2.2"), pip.__version__; assert vc.__version__ == "2026.10.19", vc.__version__; assert hashlib.sha256(pathlib.Path(vc.where()).read_bytes()).hexdigest() == "50f79f98dac192b20dbf73f35c56f0b0c557ab267ff5199d1117cc1180b70785"' \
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

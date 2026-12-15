# Release bundle fixtures

Fixed copies of the Dev (PCR0 `9caf0196…`) and Production
(PCR0 `1441e85e…`) fixture release bundles these tests assert against, as
published on the bundle hosts. The release-verification tests pin their
historical assertions to these files so a routine refresh of the embedded
bundles does not rewrite them. Do not update these files; add new fixtures
instead.

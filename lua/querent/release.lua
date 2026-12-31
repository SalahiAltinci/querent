--- The finished programs of the last release, which `:Querent install` downloads, and their
--- SHA-256 sums. They are a part of the plugin, so that a download is checked against the version
--- that the user has installed, and not against what the same server says. Written by
--- `scripts/release-publish.py`. Without a `version` there is no release yet.
return {
  version = nil,
  --- `REQUESTS` in crates/protocol of that release.
  requests = 0,
  --- By target, of the file `querent-<target>.tar.gz`.
  sums = {},
}

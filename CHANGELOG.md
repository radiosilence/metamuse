# Changelog

## Unreleased

### Added

- **Artists and albums are looked up from one shared cache.** GraphQL over HTTP and two MCP tools answer for up to a hundred artists or albums at once, by MusicBrainz id or by name, with biographies, pictures, genres, review scores, similar artists, controversies and links. What is known comes back immediately; what is missing is fetched from nine sources at the pace each allows, and the answer says when to ask again.

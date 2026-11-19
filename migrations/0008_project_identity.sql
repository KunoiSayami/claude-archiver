-- Project identity for the upstream server (feature `upstream`).
--
-- A project slug is only the working-directory path with '/' turned into '-',
-- so equal slugs on two machines can be different repositories and one
-- repository checked out at two paths has two slugs. `repo_id` is the
-- repository's root commit hash (the same in every clone and worktree); it is
-- NULL when it could not be determined (path gone, not a git repository,
-- shallow clone, or archived without the `upstream` feature).
-- Not UNIQUE here: two local checkouts of one repository are two local
-- projects. The upstream server enforces one project per repo_id itself.
ALTER TABLE projects ADD COLUMN repo_id TEXT;
-- Remote URL, credentials stripped; a human-readable label only.
ALTER TABLE projects ADD COLUMN repo_remote TEXT;
CREATE INDEX IF NOT EXISTS idx_projects_repo_id ON projects(repo_id);

-- Which repo_id each local project was last pushed with, per upstream URL, so
-- an identity found later (e.g. after --force) is sent again.
CREATE TABLE IF NOT EXISTS push_projects (
    target  TEXT NOT NULL,
    slug    TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    PRIMARY KEY (target, slug)
);

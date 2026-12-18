-- Interested parties: users who asked for email updates about an issue
-- (in addition to its submitter and assignee).
CREATE TABLE issue_watchers (
    issue_id INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (issue_id, user_id)
);
CREATE INDEX issue_watchers_user_id ON issue_watchers(user_id);

-- Per-user switch for issue update emails (on by default).
ALTER TABLE users ADD COLUMN notify_by_email BOOLEAN NOT NULL DEFAULT 1;

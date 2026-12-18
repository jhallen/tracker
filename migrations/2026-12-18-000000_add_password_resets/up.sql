-- "Forgot password" links. Only the SHA-256 of the token in the emailed
-- link is stored. A link works once and expires quickly (10 minutes).
CREATE TABLE password_resets (
    id         INTEGER PRIMARY KEY NOT NULL,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash TEXT    NOT NULL UNIQUE,
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    expires_at TIMESTAMP NOT NULL,
    used_at    TIMESTAMP
);
CREATE INDEX password_resets_user_id ON password_resets(user_id);

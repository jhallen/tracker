-- What a user does; chosen by the user on their profile. Supervisors are
-- emailed about every new request that has no assignee.
ALTER TABLE users ADD COLUMN role TEXT NOT NULL DEFAULT 'worker' CHECK (role IN ('supervisor', 'worker'));

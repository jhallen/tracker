ALTER TABLE users ADD COLUMN role TEXT NOT NULL DEFAULT 'worker' CHECK (role IN ('supervisor', 'worker'));
UPDATE users SET role = 'supervisor' WHERE notify_unassigned = 1;
ALTER TABLE users DROP COLUMN notify_unassigned;

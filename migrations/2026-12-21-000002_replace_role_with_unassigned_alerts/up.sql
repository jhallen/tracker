-- Roles are replaced by a simple choice: email me about requests that have
-- no assignee (new ones, and ones whose assignee was removed).
ALTER TABLE users ADD COLUMN notify_unassigned BOOLEAN NOT NULL DEFAULT 0;
UPDATE users SET notify_unassigned = 1 WHERE role = 'supervisor';
ALTER TABLE users DROP COLUMN role;

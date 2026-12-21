-- Periodic maintenance: each row generates an issue on `next_due`, then
-- moves `next_due` forward by `period_months`.
CREATE TABLE maintenance_schedules (
    id INTEGER PRIMARY KEY NOT NULL,
    -- Becomes the generated issue's title.
    name TEXT NOT NULL,
    -- Sanitised rich text; becomes the generated issue's description.
    description_html TEXT NOT NULL DEFAULT '',
    next_due DATE NOT NULL,
    period_months INTEGER NOT NULL CHECK (period_months BETWEEN 1 AND 120),
    -- Day of the month the user chose, so 31 Jan -> 28 Feb -> 31 Mar
    -- instead of drifting to the 28th.
    due_day INTEGER NOT NULL CHECK (due_day BETWEEN 1 AND 31),
    created_by INTEGER NOT NULL REFERENCES users(id),
    updated_by INTEGER NOT NULL REFERENCES users(id),
    created_at TIMESTAMP NOT NULL,
    updated_at TIMESTAMP NOT NULL,
    last_generated_at TIMESTAMP
);
CREATE INDEX maintenance_schedules_next_due ON maintenance_schedules(next_due);

-- Which schedule item an issue was generated from (NULL for normal issues
-- and when the item has since been removed).
ALTER TABLE issues ADD COLUMN schedule_id INTEGER REFERENCES maintenance_schedules(id) ON DELETE SET NULL;
CREATE INDEX issues_schedule_id ON issues(schedule_id);

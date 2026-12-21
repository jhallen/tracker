DROP INDEX issues_schedule_id;
ALTER TABLE issues DROP COLUMN schedule_id;
DROP TABLE maintenance_schedules;

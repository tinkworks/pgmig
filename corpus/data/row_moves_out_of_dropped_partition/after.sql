-- Division by zero when the row was dropped with t_1 instead of moved to t_2.
SELECT 1 / count(*) FROM t_2 WHERE id = 1 AND note = 'kept';

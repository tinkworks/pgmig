-- Division by zero when the view was filled while t_1 was detached.
SELECT 1 / all_rows FROM m;

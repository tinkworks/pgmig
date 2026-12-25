-- Division by zero when the rows are not as expected.
SELECT 1 / (CASE WHEN (SELECT t || '|' || n || '|' || "Mixed Case" FROM vals WHERE id = 2) = E'it''s a \\ and\na line -- pgmig:commit|-2.25|' THEN 1 ELSE 0 END);

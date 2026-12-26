DO $$
BEGIN
  IF (SELECT count(*) FROM app.t21 WHERE c14 = 'green' AND many = '{cyan,green}' AND shade::text = 'cyan' AND label = 'green') <> 1 THEN
    RAISE EXCEPTION 'the values did not survive';
  END IF;
  IF (SELECT count(*) FROM app.t21 WHERE c14 IS NULL AND many IS NULL AND shade IS NULL AND label IS NULL) <> 1 THEN
    RAISE EXCEPTION 'the nulls did not survive';
  END IF;
END $$;

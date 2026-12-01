CASE WHEN d.owner_id = viewer.id THEN 'owner' ELSE (
    SELECT role FROM (
        SELECT m.role FROM doc_members m
        WHERE m.doc_id = d.id AND m.user_id = viewer.id
        UNION ALL
        SELECT g.role FROM doc_team_grants g
        JOIN team_members tm ON tm.team_id = g.team_id
        WHERE g.doc_id = d.id AND tm.user_id = viewer.id
    ) AS candidates
    ORDER BY CASE role WHEN 'owner' THEN 5 WHEN 'edit' THEN 4
                       WHEN 'suggest' THEN 3 WHEN 'comment' THEN 2 ELSE 1 END DESC
    LIMIT 1
) END

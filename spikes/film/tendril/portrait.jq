# Reframe the camera only. Scene times and copper changes must match both cuts.
.format = "tall"
| .scenes |= map(
  if .do == "fly" then .zoom = 0.36
  elif .do == "camera" then
    if .at == 16 then .zoom = 1.06
    elif .at == 45 then .zoom = 1.08
    elif .at == 49.75 then .focus = {} | .zoom = 1.13
    elif .at == 51.5 then .focus = {} | .zoom = 1.08
    elif .at == 56 then .focus.at = [14,12] | .zoom = 0.48 | .pitch = 38
    elif .at == 56.5 then .focus = {} | .zoom = 1.1 | .yaw = -36
    elif .at == 59.75 then .focus = {} | .zoom = 1.08
    elif .at == 28 then .focus = {"at":[13.7,12.5]} | .zoom = 0.39
    elif .at == 33.5 then .zoom = 0.19
    elif .at == 35.25 then .zoom = 0.29
    elif .at == 37 then .zoom = 0.255
    elif .at == 39 then .zoom = 1.22
    elif .at == 0.5 then .zoom = 1.1
    else . end
  else . end)

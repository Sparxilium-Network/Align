# 世界重置

日期：2026-12-22

- 舊格式（`world/`、`world_nether/`、`world_the_end/`）的部分重置，原本會刪除整個資料夾。主世界的資料夾還放著 level.dat、玩家資料、地圖與資料包，會一起消失；`level-seed` 空白時，種子也跟著遺失。
- 改為只刪區塊：主世界刪 `region`、`entities`、`poi`，地獄刪 `DIM-1`，終界刪 `DIM1`。每個資料夾自己的 level.dat 都保留，種子才不會變。
- 終界的 level.dat 記錄終界龍戰鬥。只刪區塊會變成「龍已死、也沒有傳送門」，因此把 `Data.DragonFight` 改回初始狀態。整段移除也能運作，但開機會多一行 `key missing: DragonFight` 錯誤，所以改寫入初始值。
- 為此自寫一小段 NBT 讀取，只用來找出該欄位的位置，不增加相依套件。level.dat 讀不懂時直接拒絕，什麼都不刪。
- 換種子時，改寫 server.properties 前會先備份。

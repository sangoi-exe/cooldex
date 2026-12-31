#pragma once

// Shared control identities for drawing, navigation and input. A key names
// the displayed slot, turn, prompt or panel instance, not just its position.
#define ACT_NONE 0
#define ACT_NEW 1
#define ACT_PROJECT 2
#define ACT_SESSIONS 3
#define ACT_SUBMIT 4
#define ACT_STEER 5
#define ACT_QUEUE 6
#define ACT_STOP 7
#define ACT_RELEASE 8
#define ACT_MINUS 9
#define ACT_PLUS 10
#define ACT_SCALE 11
#define ACT_COPY 12
#define ACT_LATEST 13
#define ACT_HELP 14
#define ACT_FIND 15
#define ACT_SAVED 16
#define ACT_LOGIN 17
#define ACT_LINK 18
#define ACT_CANCEL 19
#define ACT_PENDING 20
#define ACT_OPTION 21
#define ACT_BACK 22
#define ACT_FOLD 23
#define ACT_MORE 24
#define ACT_SETTINGS 25

#define PANE_NONE 0
#define PANE_HELP 1
#define PANE_FIND 2
#define PANE_PICKER 3
#define PANE_DRAFTS 4
#define PANE_DRAFT 5
#define PANE_PROJECT 6
#define PANE_INBOX 7
#define PANE_REPLY 8
#define PANE_EXIT 9

#define CONTROL_ACTION 0
#define CONTROL_INDEX 4
#define CONTROL_KEY 8
#define CONTROL_SIZE 16

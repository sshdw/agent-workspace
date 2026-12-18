import { Navigate, Route, Routes } from "react-router";
import { WorkspaceShell } from "./components/WorkspaceShell.tsx";
import { AccountScreen, SignInScreen } from "./screens/EntryScreen.tsx";
import { OverviewScreen } from "./screens/OverviewScreen.tsx";
import {
  ActivityScreen,
  AgentsScreen,
  ArtifactsScreen,
  ConflictsScreen,
  InboxScreen,
  KnowledgeScreen,
  ReviewsGitScreen,
  SearchScreen,
  SettingsScreen,
  UsageScreen,
} from "./screens/OperationalScreens.tsx";
import { TasksScreen } from "./screens/TasksScreen.tsx";

export function AppRoutes() {
  return (
    <Routes>
      <Route path="/account/sign-in" element={<SignInScreen />} />
      <Route element={<WorkspaceShell />}>
        <Route path="/" element={<OverviewScreen />} />
        <Route path="/account" element={<AccountScreen />} />
        <Route path="/tasks/*" element={<TasksScreen />} />
        <Route path="/conflicts" element={<ConflictsScreen />} />
        <Route path="/reviews" element={<ReviewsGitScreen />} />
        <Route path="/agents" element={<AgentsScreen />} />
        <Route path="/inbox" element={<InboxScreen />} />
        <Route path="/knowledge" element={<KnowledgeScreen />} />
        <Route path="/artifacts" element={<ArtifactsScreen />} />
        <Route path="/usage" element={<UsageScreen />} />
        <Route path="/activity" element={<ActivityScreen />} />
        <Route path="/settings" element={<SettingsScreen />} />
        <Route path="/search" element={<SearchScreen />} />
      </Route>
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  );
}
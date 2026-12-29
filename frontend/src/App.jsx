import { BrowserRouter } from 'react-router';
import { AlfredProvider } from './context/AlfredContext.jsx';
import PrivateRoutes from './routes/PrivateRoutes.jsx';
import Routing from './routes/Routing.jsx';

export default function App() {
  return (
    <BrowserRouter>
      <PrivateRoutes>
        <AlfredProvider>
          <Routing />
        </AlfredProvider>
      </PrivateRoutes>
    </BrowserRouter>
  );
}
